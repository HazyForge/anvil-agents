// Pure timing helpers. Everything in an iso-motion spec is a function of script time `t`
// (seconds), so any frame can be rendered on demand: live, scrubbed, or under a virtual clock.

export const clamp01 = (v: number) => Math.max(0, Math.min(1, v));
export const lerp = (a: number, b: number, p: number) => a + (b - a) * p;

export const easeInOutCubic = (v: number) =>
  v < 0.5 ? 4 * v * v * v : 1 - Math.pow(-2 * v + 2, 3) / 2;
export const easeOutCubic = (v: number) => 1 - Math.pow(1 - v, 3);
/** Overshoots slightly past 1, then settles: a "pop". */
export const easeOutBack = (v: number) => {
  const c1 = 1.70158;
  const c3 = c1 + 1;
  return 1 + c3 * Math.pow(v - 1, 3) + c1 * Math.pow(v - 1, 2);
};
export const easeInOutSine = (v: number) => -(Math.cos(Math.PI * v) - 1) / 2;

/** Fade 0→1 over `fadeIn` after `start`, hold, then 1→0 over `fadeOut` ending at `end`. */
export function windowOpacity(t: number, start: number, end: number, fadeIn = 0.35, fadeOut = 0.3) {
  if (t < start || t > end) return 0;
  const a = clamp01((t - start) / fadeIn);
  const b = clamp01((end - t) / fadeOut);
  return easeOutCubic(Math.min(a, b));
}

/** Eased 0→1 progress of a `duration`-long move that starts at `start`. */
export const progressAt = (t: number, start: number, duration: number, ease = easeOutCubic) =>
  ease(clamp01((t - start) / Math.max(1e-6, duration)));

/**
 * Sample an integer keyframe track (`[t, value]` pairs, ascending `t`).
 * Jumps larger than `easeAbove` are eased in/out like a hand on a slider; smaller ones run linear.
 */
export function sampleIntKeys(keys: [number, number][], t: number, easeAbove = 100): number {
  let value = 0;
  for (let i = 0; i < keys.length; i++) {
    const [kt, kv] = keys[i];
    if (t < kt) {
      if (i === 0) return keys[0][1];
      const [pt, pv] = keys[i - 1];
      const p = (t - pt) / Math.max(1e-6, kt - pt);
      const eased = Math.abs(kv - pv) > easeAbove ? easeInOutCubic(p) : p;
      return Math.floor(pv + (kv - pv) * eased);
    }
    value = kv;
  }
  return value;
}

/** A beat in a `sequence`: absolute start/end plus `at(dt)` for times relative to its start. */
export interface Beat {
  start: number;
  end: number;
  duration: number;
  at: (dt: number) => number;
}

/**
 * Lay beats end to end: `sequence([["intro", 3.6], ["history", 5]]).beats` → `{ intro, history }`,
 * each with absolute `start`/`end` and `at(dt)`. Re-timing one beat shifts everything after it.
 */
export function sequence<K extends string>(parts: [K, number][], start = 0): { beats: Record<K, Beat>; end: number } {
  const beats = {} as Record<K, Beat>;
  let cursor = start;
  for (const [key, duration] of parts) {
    const s = cursor;
    beats[key] = { start: s, end: s + duration, duration, at: (dt: number) => s + dt };
    cursor += duration;
  }
  return { beats, end: cursor };
}

/** Index of the last key whose `at` ≤ t, or -1. */
export function keyIndexAt(keys: { at: number }[], t: number): number {
  let idx = -1;
  for (let i = 0; i < keys.length; i++) if (keys[i].at <= t) idx = i;
  return idx;
}
