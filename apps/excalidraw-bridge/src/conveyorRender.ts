import type {
  BeltChevronStyle,
  BeltRailStyle,
  IsoCoord,
  IsoDir,
  IsoPalette,
  ParcelShape,
  RenderPrimitive,
  SplitterExit,
} from "./types";

export interface Pt {
  x: number;
  y: number;
}

export interface ConveyorPaletteStyle {
  stroke: string;
  top: string;
  left: string;
  right: string;
  text: string;
  glow: string;
}

export type ConveyorMotionMode = "on" | "fast" | "off";

export interface ShowcaseConveyorState {
  /** Current Showcase script time in seconds. */
  t: number;
  /** Deterministic per-parcel launch times in script seconds (keyed by parcel.id). */
  parcelLaunchSec: Record<string, number>;
  /** Deterministic per-parcel consume times in script seconds (e.g. burst bundle entering Cutter on BurstCategorized). */
  parcelConsumeSec?: Record<string, number>;
  /** Constant travel speed along belts (iso cells / script second). */
  beltCellsPerSec: number;
  /** Pause duration at destination `in` dock before entering factory (script seconds). */
  dockHoldSec: number;
  /** Duration of smooth slide from `in` dock into factory housing (script seconds). */
  entrySec: number;
}

export type ParcelPhase = "waiting" | "belt" | "dock" | "entering" | "entered";

export interface EvaluatedParcel {
  parcel: Extract<RenderPrimitive, { kind: "conveyor_parcel" }>;
  phase: ParcelPhase;
  pos: IsoCoord;
  /** 0..1 progress within current phase. */
  phaseProgress: number;
  /** 0..1 visual scale (shrinks smoothly as parcel enters factory threshold). */
  scale: number;
  /** 0..1 visual opacity. */
  opacity: number;
  /** True while parcel is near/crossing the Splitter Hub (drives diverter vane). */
  atSplitter: boolean;
  /** Distance from splitter center along polyline (smaller = closer to center). */
  splitterDist: number;
  /** True while burst bundle is riding the History Stack -> Categorizer intake conveyor. */
  onBurstIn: boolean;
  /** True while outgoing chat reply box is riding Outbound Chat Bus -> History Stack conveyor. */
  onOutboundChat: boolean;
  /** True while parcel is on the mixed trunk (before splitter). */
  onTrunk: boolean;
  /** True while parcel is on its destination branch belt (after splitter). */
  onBranch: boolean;
  /** True while parcel just arrived at or is entering the destination dock. */
  atDock: boolean;
}

export interface SmoothedBeltSample {
  x: number;
  y: number;
  z: number;
  /** Unit forward tangent in XY plane */
  tx: number;
  ty: number;
  /** Unit left normal in XY plane (-ty, tx) */
  nx: number;
  ny: number;
  /** Cumulative 3D arc length from start */
  dist: number;
  /** Left & right top-edge world XY offsets for any rail/deck half-width (safe against tight inner-curve folding) */
  arcCenterX: number | null;
  arcCenterY: number | null;
  arcRadius: number;
  /** +1 if turning left (inner = left), -1 if turning right (inner = right), 0 on straight segments */
  arcTurnSign: number;
}

export function beltFilletRadius(halfW: number): number {
  return Math.max(halfW * 1.65, 1.35);
}

/**
 * Compute offset point `(x, y)` on the left (`side = +1`) or right (`side = -1`) of a smoothed belt sample.
 * On tight curves where `r < offset + minInner`, clamps inner radius radially from the arc center so
 * inside rails & edges stay smooth and NEVER fold or self-intersect.
 */
function sampleOffsetXY(
  s: SmoothedBeltSample,
  side: 1 | -1,
  offset: number
): { x: number; y: number } {
  if (s.arcCenterX !== null && s.arcCenterY !== null && s.arcTurnSign !== 0) {
    const isInner = side === s.arcTurnSign;
    const radX = (s.x - s.arcCenterX) / Math.max(1e-6, s.arcRadius);
    const radY = (s.y - s.arcCenterY) / Math.max(1e-6, s.arcRadius);
    const rEff = isInner ? Math.max(0.05, s.arcRadius - offset) : s.arcRadius + offset;
    return {
      x: s.arcCenterX + radX * rEff,
      y: s.arcCenterY + radY * rEff,
    };
  }
  return {
    x: s.x + s.nx * (offset * side),
    y: s.y + s.ny * (offset * side),
  };
}

/**
 * Convert an orthogonal (or general) 3D waypoint polyline into a smooth C¹ circular-fillet ribbon centerline.
 * Preserves exact start/end port anchors and optionally tracks the arc-length distance of `splitIdx`.
 */
export function buildSmoothedBeltPath(
  rawPts: IsoCoord[],
  targetRadius: number,
  splitWaypointIdx?: number
): { samples: SmoothedBeltSample[]; totalLen: number; splitDist: number } {
  // 1. Deduplicate near-identical consecutive points while remapping splitWaypointIdx
  const pts: IsoCoord[] = [];
  let mappedSplitIdx = splitWaypointIdx ?? -1;
  for (let i = 0; i < rawPts.length; i++) {
    const p = rawPts[i];
    const prev = pts[pts.length - 1];
    if (
      prev &&
      Math.hypot(p.x - prev.x, p.y - prev.y) < 1e-4 &&
      Math.abs(p.z - prev.z) < 1e-4
    ) {
      if (i === splitWaypointIdx) mappedSplitIdx = pts.length - 1;
      continue;
    }
    if (i === splitWaypointIdx) mappedSplitIdx = pts.length;
    pts.push(p);
  }

  if (pts.length === 0) {
    return { samples: [], totalLen: 0, splitDist: 0 };
  }
  if (pts.length === 1) {
    return {
      samples: [
        {
          x: pts[0].x,
          y: pts[0].y,
          z: pts[0].z,
          tx: 1,
          ty: 0,
          nx: 0,
          ny: 1,
          dist: 0,
          arcCenterX: null,
          arcCenterY: null,
          arcRadius: 0,
          arcTurnSign: 0,
        },
      ],
      totalLen: 0,
      splitDist: 0,
    };
  }

  const n = pts.length;
  const samples: SmoothedBeltSample[] = [];
  let totalDist = 0;
  let splitDist = 0;
  let splitCaptured = false;

  const pushSample = (
    x: number,
    y: number,
    z: number,
    tx: number,
    ty: number,
    arcCenterX: number | null = null,
    arcCenterY: number | null = null,
    arcRadius = 0,
    arcTurnSign = 0
  ) => {
    const prev = samples[samples.length - 1];
    if (prev) {
      const step = Math.hypot(x - prev.x, y - prev.y, z - prev.z);
      if (step < 1e-4) {
        // Update tangent/arc metadata on degenerate join if needed
        return;
      }
      totalDist += step;
    }
    const tLen = Math.hypot(tx, ty) || 1;
    const utx = tx / tLen;
    const uty = ty / tLen;
    samples.push({
      x,
      y,
      z,
      tx: utx,
      ty: uty,
      nx: -uty,
      ny: utx,
      dist: totalDist,
      arcCenterX,
      arcCenterY,
      arcRadius,
      arcTurnSign,
    });
  };

  // Precompute per-corner fillet radii so adjacent corners never consume past their shared segment's midpoint
  const cornerRadii = new Array<number>(n).fill(0);
  for (let i = 1; i < n - 1; i++) {
    const a = pts[i - 1];
    const c = pts[i];
    const b = pts[i + 1];
    if (Math.abs(a.z - c.z) > 1e-3 || Math.abs(b.z - c.z) > 1e-3) continue;
    const len1 = Math.hypot(c.x - a.x, c.y - a.y);
    const len2 = Math.hypot(b.x - c.x, b.y - c.y);
    if (len1 < 0.25 || len2 < 0.25) continue;
    const u1x = (c.x - a.x) / len1;
    const u1y = (c.y - a.y) / len1;
    const u2x = (b.x - c.x) / len2;
    const u2y = (b.y - c.y) / len2;
    const dot = u1x * u2x + u1y * u2y;
    if (Math.abs(dot) > 0.985) continue; // collinear or 180°

    // Free endpoints aren't filleted, so a corner adjacent to an endpoint can take up to 80% of that stub!
    const max1 = i - 1 === 0 ? Math.max(0, len1 - 0.24) * 0.92 : len1 * 0.48;
    const max2 = i + 1 === n - 1 ? Math.max(0, len2 - 0.24) * 0.92 : len2 * 0.48;
    const r = Math.min(targetRadius, max1, max2);
    if (r >= 0.22) {
      cornerRadii[i] = r;
    }
  }

  // Initial point
  {
    const d0x = pts[1].x - pts[0].x;
    const d0y = pts[1].y - pts[0].y;
    const d0l = Math.hypot(d0x, d0y) || 1;
    pushSample(pts[0].x, pts[0].y, pts[0].z, d0x / d0l, d0y / d0l);
    if (mappedSplitIdx === 0) {
      splitDist = 0;
      splitCaptured = true;
    }
  }

  const ARC_STEPS = 10;

  for (let i = 1; i < n - 1; i++) {
    const a = pts[i - 1];
    const c = pts[i];
    const b = pts[i + 1];
    const len1 = Math.hypot(c.x - a.x, c.y - a.y) || 1;
    const len2 = Math.hypot(b.x - c.x, b.y - c.y) || 1;
    const u1x = (c.x - a.x) / len1;
    const u1y = (c.y - a.y) / len1;
    const u2x = (b.x - c.x) / len2;
    const u2y = (b.y - c.y) / len2;
    const r = cornerRadii[i];

    if (r <= 0) {
      // Elevation ramp or collinear vertex — keep exact
      pushSample(c.x, c.y, c.z, u1x, u1y);
      if (i === mappedSplitIdx) {
        splitDist = totalDist;
        splitCaptured = true;
      }
      continue;
    }

    const t1x = c.x - u1x * r;
    const t1y = c.y - u1y * r;
    const t2x = c.x + u2x * r;
    const t2y = c.y + u2y * r;
    const dot = u1x * u2x + u1y * u2y;
    const cross = u1x * u2y - u1y * u2x;
    const turnSign = cross >= 0 ? 1 : -1;

    // Exact circular quarter-arc for 90° orthogonal bends (constant concentric rail width!)
    if (Math.abs(dot) < 0.08) {
      const ox = t1x + u2x * r;
      const oy = t1y + u2y * r;

      // End of incoming straight segment (also arc start theta = 0)
      pushSample(t1x, t1y, c.z, u1x, u1y, ox, oy, r, turnSign);

      for (let k = 1; k < ARC_STEPS; k++) {
        const theta = (k / ARC_STEPS) * (Math.PI * 0.5);
        const cosT = Math.cos(theta);
        const sinT = Math.sin(theta);
        const px = ox - u2x * (r * cosT) + u1x * (r * sinT);
        const py = oy - u2y * (r * cosT) + u1y * (r * sinT);
        const tx = u1x * cosT + u2x * sinT;
        const ty = u1y * cosT + u2y * sinT;
        pushSample(px, py, c.z, tx, ty, ox, oy, r, turnSign);
        if (i === mappedSplitIdx && k === Math.floor(ARC_STEPS / 2)) {
          splitDist = totalDist;
          splitCaptured = true;
        }
      }

      // End of arc / start of outgoing straight segment (theta = pi/2)
      pushSample(t2x, t2y, c.z, u2x, u2y, ox, oy, r, turnSign);
    } else {
      // Smooth quadratic Bézier fillet fallback for any non-90° bend
      pushSample(t1x, t1y, c.z, u1x, u1y);
      for (let k = 1; k < ARC_STEPS; k++) {
        const u = k / ARC_STEPS;
        const om = 1 - u;
        const px = om * om * t1x + 2 * om * u * c.x + u * u * t2x;
        const py = om * om * t1y + 2 * om * u * c.y + u * u * t2y;
        const tx = 2 * om * (c.x - t1x) + 2 * u * (t2x - c.x);
        const ty = 2 * om * (c.y - t1y) + 2 * u * (t2y - c.y);
        pushSample(px, py, c.z, tx, ty);
        if (i === mappedSplitIdx && k === Math.floor(ARC_STEPS / 2)) {
          splitDist = totalDist;
          splitCaptured = true;
        }
      }
      pushSample(t2x, t2y, c.z, u2x, u2y);
    }
  }

  // Final point
  {
    const a = pts[n - 2];
    const b = pts[n - 1];
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    const dl = Math.hypot(dx, dy) || 1;
    pushSample(b.x, b.y, b.z, dx / dl, dy / dl);
    if (!splitCaptured && mappedSplitIdx >= n - 1) {
      splitDist = totalDist;
    }
  }

  return { samples, totalLen: totalDist, splitDist };
}

function sampleSmoothedBelt(samples: SmoothedBeltSample[], dist: number): SmoothedBeltSample {
  if (samples.length === 0) {
    return {
      x: 0,
      y: 0,
      z: 0,
      tx: 1,
      ty: 0,
      nx: 0,
      ny: 1,
      dist: 0,
      arcCenterX: null,
      arcCenterY: null,
      arcRadius: 0,
      arcTurnSign: 0,
    };
  }
  if (samples.length === 1 || dist <= 0) return samples[0];
  const last = samples[samples.length - 1];
  if (dist >= last.dist) return last;

  // Binary search on monotonically increasing `dist`
  let lo = 0;
  let hi = samples.length - 1;
  while (lo + 1 < hi) {
    const mid = (lo + hi) >> 1;
    if (samples[mid].dist <= dist) lo = mid;
    else hi = mid;
  }
  const a = samples[lo];
  const b = samples[hi];
  const segLen = Math.max(1e-6, b.dist - a.dist);
  const u = (dist - a.dist) / segLen;
  const tx = a.tx + (b.tx - a.tx) * u;
  const ty = a.ty + (b.ty - a.ty) * u;
  const tl = Math.hypot(tx, ty) || 1;
  const utx = tx / tl;
  const uty = ty / tl;
  return {
    x: a.x + (b.x - a.x) * u,
    y: a.y + (b.y - a.y) * u,
    z: a.z + (b.z - a.z) * u,
    tx: utx,
    ty: uty,
    nx: -uty,
    ny: utx,
    dist,
    arcCenterX: null,
    arcCenterY: null,
    arcRadius: 0,
    arcTurnSign: 0,
  };
}

export function polyLengths(pts: IsoCoord[]): { cum: number[]; total: number } {
  const cum: number[] = [0];
  let total = 0;
  for (let i = 1; i < pts.length; i++) {
    const dx = pts[i].x - pts[i - 1].x;
    const dy = pts[i].y - pts[i - 1].y;
    const dz = pts[i].z - pts[i - 1].z;
    total += Math.hypot(dx, dy, dz);
    cum.push(total);
  }
  return { cum, total };
}

export function samplePolyline(pts: IsoCoord[], cum: number[], dist: number): IsoCoord {
  if (pts.length === 0) return { x: 0, y: 0, z: 0 };
  if (pts.length === 1 || dist <= 0) return pts[0];
  const total = cum[cum.length - 1] ?? 0;
  if (dist >= total) return pts[pts.length - 1];
  for (let i = 1; i < pts.length; i++) {
    if (dist <= cum[i]) {
      const segLen = Math.max(1e-6, cum[i] - cum[i - 1]);
      const u = (dist - cum[i - 1]) / segLen;
      const a = pts[i - 1];
      const b = pts[i];
      return {
        x: a.x + (b.x - a.x) * u,
        y: a.y + (b.y - a.y) * u,
        z: a.z + (b.z - a.z) * u,
      };
    }
  }
  return pts[pts.length - 1];
}

function easeInOutCubic(t: number): number {
  const c = Math.max(0, Math.min(1, t));
  return c < 0.5 ? 4 * c * c * c : 1 - Math.pow(-2 * c + 2, 3) / 2;
}

/**
 * Pure parcel trajectory evaluation for both Showcase (script time `t`) and Live (`now` ms).
 * Guarantees zero backend coupling, deterministic scrubbing, and instant settle when `mode === "off"`.
 */
export function evaluateParcelMotion(
  parcel: Extract<RenderPrimitive, { kind: "conveyor_parcel" }>,
  opts: {
    mode: ConveyorMotionMode;
    nowMs: number;
    liveLaunchMs: number;
    liveConsumedMs?: number;
    showcase: ShowcaseConveyorState | null;
  }
): EvaluatedParcel {
  const path = parcel.path;
  const isBurstIn = parcel.lane === "burst_in";
  const isOutboundChat = parcel.lane === "outbound_chat";
  const parcelHalfW = isBurstIn
    ? 1.025
    : isOutboundChat
      ? 0.875
      : parcel.lane === "fluff"
        ? 0.525
        : parcel.lane === "project" || parcel.lane === "new_project"
          ? 0.825
          : 0.775;
  const splitIdx = Math.max(0, Math.min(path.length - 1, parcel.splitter_waypoint_index));
  const smoothed = buildSmoothedBeltPath(path, beltFilletRadius(parcelHalfW), splitIdx);
  const total = smoothed.totalLen;
  const splitDist = smoothed.splitDist;
  const dockPt = path[path.length - 1] ?? parcel.entry_target;

  // Dedicated lifecycle for chopped-together Burst Bundles riding History Stack -> Categorizer:
  // Glides along `belt_history_to_cat`, holds visibly at `cat_in_dock` (or queues cleanly behind
  // earlier bursts) until Categorizer consumes it (`factory_claimed`), then slides into the Cutter!
  if (isBurstIn) {
    const stopDist = Math.max(0.8, total - parcel.batch_slot * 2.45);
    const holdSample = sampleSmoothedBelt(smoothed.samples, stopDist);
    const holdPt: IsoCoord =
      parcel.batch_slot === 0
        ? dockPt
        : { x: holdSample.x, y: holdSample.y, z: holdSample.z };

    if (!opts.showcase && opts.mode === "off") {
      if (parcel.factory_claimed) {
        return {
          parcel,
          phase: "entered",
          pos: parcel.entry_target,
          phaseProgress: 1,
          scale: 0,
          opacity: 0,
          atSplitter: false,
          splitterDist: Infinity,
          onBurstIn: false,
          onOutboundChat: false,
          onTrunk: false,
          onBranch: false,
          atDock: false,
        };
      }
      return {
        parcel,
        phase: "dock",
        pos: holdPt,
        phaseProgress: 1,
        scale: 1,
        opacity: 1,
        atSplitter: false,
        splitterDist: Infinity,
        onBurstIn: true,
        onOutboundChat: false,
        onTrunk: false,
        onBranch: false,
        atDock: parcel.batch_slot === 0,
      };
    }

    let elapsedSec: number;
    let beltDurSec: number;
    let entrySec: number;
    let afterConsumeSec: number | null = null;

    if (opts.showcase) {
      const launch = opts.showcase.parcelLaunchSec[parcel.id];
      if (launch === undefined) {
        if (!parcel.factory_claimed) {
          return {
            parcel,
            phase: "dock",
            pos: holdPt,
            phaseProgress: 1,
            scale: 1,
            opacity: 1,
            atSplitter: false,
            splitterDist: Infinity,
            onBurstIn: true,
            onOutboundChat: false,
            onTrunk: false,
            onBranch: false,
            atDock: parcel.batch_slot === 0,
          };
        }
        return {
          parcel,
          phase: "entered",
          pos: parcel.entry_target,
          phaseProgress: 1,
          scale: 0,
          opacity: 0,
          atSplitter: false,
          splitterDist: Infinity,
          onBurstIn: false,
          onOutboundChat: false,
          onTrunk: false,
          onBranch: false,
          atDock: false,
        };
      }
      elapsedSec = opts.showcase.t - launch;
      const speed = Math.max(4, opts.showcase.beltCellsPerSec);
      beltDurSec = Math.max(0.55, stopDist / speed);
      entrySec = opts.showcase.entrySec;
      if (parcel.factory_claimed) {
        const consumeSec = opts.showcase.parcelConsumeSec?.[parcel.id] ?? launch + beltDurSec;
        const enterStart = Math.max(consumeSec, launch + beltDurSec);
        afterConsumeSec = opts.showcase.t - enterStart;
      }
    } else {
      const isFast = opts.mode === "fast";
      elapsedSec = (opts.nowMs - opts.liveLaunchMs) / 1000;
      const speed = isFast ? 48 : 20;
      beltDurSec = Math.max(isFast ? 0.2 : 0.48, Math.min(isFast ? 0.55 : 1.25, stopDist / speed));
      entrySec = isFast ? 0.14 : 0.34;
      if (parcel.factory_claimed) {
        const consumeMs = opts.liveConsumedMs ?? opts.liveLaunchMs + beltDurSec * 1000;
        const enterStartMs = Math.max(consumeMs, opts.liveLaunchMs + beltDurSec * 1000);
        afterConsumeSec = (opts.nowMs - enterStartMs) / 1000;
      }
    }

    if (elapsedSec < 0) {
      // If a burst parcel is already present in the scene while a held showcase clock hasn't
      // reached its scripted launch time (e.g. manual timeline scrubbing in `?showcase=hold`),
      // render it visibly parked at its belt/dock slot rather than hiding it!
      if (opts.showcase && !parcel.factory_claimed) {
        return {
          parcel,
          phase: "dock",
          pos: holdPt,
          phaseProgress: 1,
          scale: 1,
          opacity: 1,
          atSplitter: false,
          splitterDist: Infinity,
          onBurstIn: true,
          onOutboundChat: false,
          onTrunk: false,
          onBranch: false,
          atDock: parcel.batch_slot === 0,
        };
      }
      const startPt = path[0] ?? holdPt;
      return {
        parcel,
        phase: "waiting",
        pos: startPt,
        phaseProgress: 0,
        scale: 0.88,
        opacity: elapsedSec > -0.25 ? 0.85 : 0,
        atSplitter: false,
        splitterDist: Infinity,
        onBurstIn: true,
        onOutboundChat: false,
        onTrunk: false,
        onBranch: false,
        atDock: false,
      };
    }

    if (elapsedSec < beltDurSec) {
      const u = elapsedSec / Math.max(1e-6, beltDurSec);
      const dist = u * stopDist;
      const s = sampleSmoothedBelt(smoothed.samples, dist);
      return {
        parcel,
        phase: "belt",
        pos: { x: s.x, y: s.y, z: s.z },
        phaseProgress: u,
        scale: 1,
        opacity: 1,
        atSplitter: false,
        splitterDist: Infinity,
        onBurstIn: true,
        onOutboundChat: false,
        onTrunk: false,
        onBranch: false,
        atDock: parcel.batch_slot === 0 && stopDist - dist < 1.6,
      };
    }

    if (!parcel.factory_claimed || afterConsumeSec === null || afterConsumeSec < 0) {
      return {
        parcel,
        phase: "dock",
        pos: holdPt,
        phaseProgress: 1,
        scale: 1,
        opacity: 1,
        atSplitter: false,
        splitterDist: Infinity,
        onBurstIn: true,
        onOutboundChat: false,
        onTrunk: false,
        onBranch: false,
        atDock: parcel.batch_slot === 0,
      };
    }

    if (afterConsumeSec < entrySec) {
      const u = easeInOutCubic(afterConsumeSec / Math.max(1e-6, entrySec));
      const pos: IsoCoord = {
        x: dockPt.x + (parcel.entry_target.x - dockPt.x) * u,
        y: dockPt.y + (parcel.entry_target.y - dockPt.y) * u,
        z: dockPt.z + (parcel.entry_target.z - dockPt.z) * u,
      };
      return {
        parcel,
        phase: "entering",
        pos,
        phaseProgress: u,
        scale: 1 - u * 0.42,
        opacity: u < 0.72 ? 1 : Math.max(0, 1 - (u - 0.72) / 0.28),
        atSplitter: false,
        splitterDist: Infinity,
        onBurstIn: true,
        onOutboundChat: false,
        onTrunk: false,
        onBranch: false,
        atDock: true,
      };
    }

    return {
      parcel,
      phase: "entered",
      pos: parcel.entry_target,
      phaseProgress: 1,
      scale: 0,
      opacity: 0,
      atSplitter: false,
      splitterDist: Infinity,
      onBurstIn: false,
      onOutboundChat: false,
      onTrunk: false,
      onBranch: false,
      atDock: false,
    };
  }

  if (!opts.showcase && opts.mode === "off") {
    return {
      parcel,
      phase: "entered",
      pos: parcel.entry_target,
      phaseProgress: 1,
      scale: 0,
      opacity: 0,
      atSplitter: false,
      splitterDist: Infinity,
      onBurstIn: false,
      onOutboundChat: false,
      onTrunk: false,
      onBranch: false,
      atDock: false,
    };
  }

  let elapsedSec: number;
  let beltDurSec: number;
  let dockHoldSec: number;
  let entrySec: number;

  if (opts.showcase) {
    const launch = opts.showcase.parcelLaunchSec[parcel.id];
    if (launch === undefined) {
      // Parcel predates or isn't in showcase schedule -> settled
      return {
        parcel,
        phase: "entered",
        pos: parcel.entry_target,
        phaseProgress: 1,
        scale: 0,
        opacity: 0,
        atSplitter: false,
        splitterDist: Infinity,
        onBurstIn: false,
        onOutboundChat: false,
        onTrunk: false,
        onBranch: false,
        atDock: false,
      };
    }
    elapsedSec = opts.showcase.t - launch;
    const speed = Math.max(4, opts.showcase.beltCellsPerSec);
    beltDurSec = Math.max(0.7, total / speed);
    dockHoldSec = opts.showcase.dockHoldSec;
    entrySec = opts.showcase.entrySec;
  } else {
    const isFast = opts.mode === "fast";
    elapsedSec = (opts.nowMs - opts.liveLaunchMs) / 1000;
    const speed = isFast ? 58 : 26;
    beltDurSec = Math.max(isFast ? 0.24 : 0.65, Math.min(isFast ? 0.6 : 1.55, total / speed));
    dockHoldSec = isFast ? 0.08 : 0.22;
    entrySec = isFast ? 0.14 : 0.34;
  }

  if (elapsedSec < 0) {
    const startPt = path[0] ?? dockPt;
    return {
      parcel,
      phase: "waiting",
      pos: startPt,
      phaseProgress: 0,
      scale: 0.85,
      opacity: elapsedSec > -0.25 ? 0.8 : 0,
      atSplitter: false,
      splitterDist: Infinity,
      onBurstIn: false,
      onOutboundChat: false,
      onTrunk: false,
      onBranch: false,
      atDock: false,
    };
  }

  if (elapsedSec < beltDurSec) {
    const u = elapsedSec / Math.max(1e-6, beltDurSec);
    const dist = u * total;
    const s = sampleSmoothedBelt(smoothed.samples, dist);
    const pos: IsoCoord = { x: s.x, y: s.y, z: s.z };
    const sDist = isOutboundChat ? Infinity : Math.abs(dist - splitDist);
    return {
      parcel,
      phase: "belt",
      pos,
      phaseProgress: u,
      scale: 1,
      opacity: 1,
      atSplitter: !isOutboundChat && sDist < 3.4,
      splitterDist: sDist,
      onBurstIn: false,
      onOutboundChat: isOutboundChat,
      onTrunk: !isOutboundChat && dist <= splitDist + 0.8,
      onBranch: !isOutboundChat && dist >= splitDist - 0.8,
      atDock: total - dist < 1.8,
    };
  }

  const afterBelt = elapsedSec - beltDurSec;
  if (afterBelt < dockHoldSec) {
    const u = afterBelt / Math.max(1e-6, dockHoldSec);
    return {
      parcel,
      phase: "dock",
      pos: dockPt,
      phaseProgress: u,
      scale: 1,
      opacity: 1,
      atSplitter: false,
      splitterDist: Infinity,
      onBurstIn: false,
      onOutboundChat: isOutboundChat,
      onTrunk: false,
      onBranch: false,
      atDock: true,
    };
  }

  const afterDock = afterBelt - dockHoldSec;
  if (afterDock < entrySec) {
    const u = easeInOutCubic(afterDock / Math.max(1e-6, entrySec));
    const isFluff = parcel.lane === "fluff";
    const arcLift = isFluff ? Math.sin(Math.PI * u) * 1.15 : 0;
    const pos: IsoCoord = {
      x: dockPt.x + (parcel.entry_target.x - dockPt.x) * u,
      y: dockPt.y + (parcel.entry_target.y - dockPt.y) * u,
      z: dockPt.z + (parcel.entry_target.z - dockPt.z) * u + arcLift,
    };
    return {
      parcel,
      phase: "entering",
      pos,
      phaseProgress: u,
      scale: 1 - u * 0.45,
      opacity: u < 0.72 ? 1 : Math.max(0, 1 - (u - 0.72) / 0.28),
      atSplitter: false,
      splitterDist: Infinity,
      onBurstIn: false,
      onOutboundChat: isOutboundChat,
      onTrunk: false,
      onBranch: false,
      atDock: true,
    };
  }

  return {
    parcel,
    phase: "entered",
    pos: parcel.entry_target,
    phaseProgress: 1,
    scale: 0,
    opacity: 0,
    atSplitter: false,
    splitterDist: Infinity,
    onBurstIn: false,
    onOutboundChat: false,
    onTrunk: false,
    onBranch: false,
    atDock: false,
  };
}

function drawQuad(ctx: CanvasRenderingContext2D, pts: Pt[], fill: string, stroke?: string, lw = 1) {
  ctx.beginPath();
  ctx.moveTo(pts[0].x, pts[0].y);
  for (let i = 1; i < pts.length; i++) ctx.lineTo(pts[i].x, pts[i].y);
  ctx.closePath();
  ctx.fillStyle = fill;
  ctx.fill();
  if (stroke) {
    ctx.strokeStyle = stroke;
    ctx.lineWidth = lw;
    ctx.stroke();
  }
}

function drawSlab3D(
  ctx: CanvasRenderingContext2D,
  toScreen: (x: number, y: number, z: number) => Pt,
  x: number,
  y: number,
  z: number,
  w: number,
  d: number,
  h: number,
  topFill: string,
  leftFill: string,
  rightFill: string,
  stroke: string,
  lineWidth = 1.1
): Pt[] {
  const p000 = toScreen(x, y, z);
  const p100 = toScreen(x + w, y, z);
  const p110 = toScreen(x + w, y + d, z);
  const p010 = toScreen(x, y + d, z);

  const p001 = toScreen(x, y, z + h);
  const p101 = toScreen(x + w, y, z + h);
  const p111 = toScreen(x + w, y + d, z + h);
  const p011 = toScreen(x, y + d, z + h);

  // Left-front (+y) face
  drawQuad(ctx, [p010, p110, p111, p011], leftFill, stroke, lineWidth * 0.9);
  // Right-front (+x) face
  drawQuad(ctx, [p100, p110, p111, p101], rightFill, stroke, lineWidth * 0.9);
  // Top (+z) face
  drawQuad(ctx, [p001, p101, p111, p011], topFill, stroke, lineWidth);

  return [p001, p101, p100, p110, p010, p011];
}

function drawRoundedPill(
  ctx: CanvasRenderingContext2D,
  cx: number,
  cy: number,
  text: string,
  bg: string,
  fg: string,
  border: string,
  zoom: number
) {
  const fs = Math.max(8, Math.min(11, 9.2 * zoom));
  ctx.save();
  ctx.font = `800 ${fs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
  const tw = ctx.measureText(text).width;
  const pw = tw + 9;
  const ph = fs + 5;
  const left = cx - pw * 0.5;
  const top = cy - ph * 0.5;
  const r = 4;
  ctx.beginPath();
  ctx.moveTo(left + r, top);
  ctx.arcTo(left + pw, top, left + pw, top + ph, r);
  ctx.arcTo(left + pw, top + ph, left, top + ph, r);
  ctx.arcTo(left, top + ph, left, top, r);
  ctx.arcTo(left, top, left + pw, top, r);
  ctx.closePath();
  ctx.fillStyle = bg;
  ctx.fill();
  ctx.strokeStyle = border;
  ctx.lineWidth = 1.1;
  ctx.stroke();
  ctx.fillStyle = fg;
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText(text, cx, cy + 0.5);
  ctx.restore();
}

function blendHexColor(hexA: string, hexB: string, t: number): string {
  const c = Math.max(0, Math.min(1, t));
  const a = parseInt(hexA.slice(1), 16);
  const b = parseInt(hexB.slice(1), 16);
  const ar = (a >> 16) & 255;
  const ag = (a >> 8) & 255;
  const ab = a & 255;
  const br = (b >> 16) & 255;
  const bg = (b >> 8) & 255;
  const bb = b & 255;
  const rr = Math.round(ar + (br - ar) * c);
  const rg = Math.round(ag + (bg - ag) * c);
  const rb = Math.round(ab + (bb - ab) * c);
  return `rgb(${rr}, ${rg}, ${rb})`;
}

/**
 * Draw a seamless, curved 3D isometric conveyor belt ribbon with continuous rails & rotating chevrons.
 * Replaces overlapped corner slabs with exact circular-fillet 3D extrusions and a single continuous deck.
 */
export function drawIsoBeltRun(
  ctx: CanvasRenderingContext2D,
  toScreen: (x: number, y: number, z: number) => Pt,
  belt: Extract<RenderPrimitive, { kind: "belt_run" }>,
  pal: ConveyorPaletteStyle,
  activeFlow: boolean,
  phaseTimeMs: number,
  zoom: number,
  isHovered: boolean
): Pt[] {
  const pts = belt.waypoints;
  if (pts.length < 2) return [];

  const halfW = belt.width * 0.5;
  const bedH = 0.44;
  const isChute = belt.rail_style === "chute";
  const topColor = isChute ? "#e2e8f0" : activeFlow ? "#334155" : "#475569";
  const leftColor = isChute ? "#94a3b8" : "#1e293b";
  const rightColor = isChute ? "#cbd5e1" : "#334155";
  const edgeStroke = isHovered ? "#2563eb" : activeFlow ? pal.stroke : "#334155";

  const { samples, totalLen } = buildSmoothedBeltPath(pts, beltFilletRadius(halfW));
  if (samples.length < 2) return [];

  // Split into contiguous elevation spans (1 single span for planar belts; ground + bridge spans if lifted)
  type Span = { samples: SmoothedBeltSample[]; maxZ: number };
  const spans: Span[] = [];
  let curSpan: SmoothedBeltSample[] = [samples[0]];
  let curElevated = samples[0].z > 0.15;
  for (let i = 1; i < samples.length; i++) {
    const s = samples[i];
    const elev = s.z > 0.15;
    if (elev !== curElevated && curSpan.length >= 2) {
      curSpan.push(s);
      spans.push({
        samples: curSpan,
        maxZ: curSpan.reduce((m, p) => Math.max(m, p.z), 0),
      });
      curSpan = [samples[i - 1], s];
      curElevated = elev;
    } else {
      curSpan.push(s);
    }
  }
  if (curSpan.length >= 2) {
    spans.push({
      samples: curSpan,
      maxZ: curSpan.reduce((m, p) => Math.max(m, p.z), 0),
    });
  }
  spans.sort((a, b) => a.maxZ - b.maxZ);

  let hitPoly: Pt[] = [];

  for (const span of spans) {
    const sp = span.samples;
    const m = sp.length;
    const isBridge = span.maxZ > 0.15;

    const leftWorld: { x: number; y: number; z: number }[] = new Array(m);
    const rightWorld: { x: number; y: number; z: number }[] = new Array(m);
    const leftBot: Pt[] = new Array(m);
    const leftTop: Pt[] = new Array(m);
    const rightBot: Pt[] = new Array(m);
    const rightTop: Pt[] = new Array(m);

    for (let i = 0; i < m; i++) {
      const s = sp[i];
      const lw = sampleOffsetXY(s, 1, halfW);
      const rw = sampleOffsetXY(s, -1, halfW);
      leftWorld[i] = { x: lw.x, y: lw.y, z: s.z };
      rightWorld[i] = { x: rw.x, y: rw.y, z: s.z };
      leftBot[i] = toScreen(lw.x, lw.y, s.z);
      leftTop[i] = toScreen(lw.x, lw.y, s.z + bedH);
      rightBot[i] = toScreen(rw.x, rw.y, s.z);
      rightTop[i] = toScreen(rw.x, rw.y, s.z + bedH);
    }

    // Pass 1: Continuous curved ground shadow underneath lifted 3D bridge spans
    if (isBridge) {
      ctx.save();
      ctx.beginPath();
      const s0 = toScreen(leftWorld[0].x, leftWorld[0].y, 0.04);
      ctx.moveTo(s0.x, s0.y);
      for (let i = 1; i < m; i++) {
        const p = toScreen(leftWorld[i].x, leftWorld[i].y, 0.04);
        ctx.lineTo(p.x, p.y);
      }
      for (let i = m - 1; i >= 0; i--) {
        const p = toScreen(rightWorld[i].x, rightWorld[i].y, 0.04);
        ctx.lineTo(p.x, p.y);
      }
      ctx.closePath();
      ctx.fillStyle = "rgba(15, 23, 42, 0.24)";
      ctx.fill();
      ctx.restore();
    }

    // Pass 2: Seamless 3D extruded curved side walls (front-facing quads sorted back-to-front)
    type WallQuad = {
      botA: Pt;
      botB: Pt;
      topB: Pt;
      topA: Pt;
      fill: string;
      depth: number;
      drawSilhouetteStart: boolean;
      drawSilhouetteEnd: boolean;
    };
    const walls: WallQuad[] = [];

    const collectEdgeWalls = (
      worldPts: { x: number; y: number; z: number }[],
      botPts: Pt[],
      topPts: Pt[],
      normalSign: 1 | -1
    ) => {
      const vis: boolean[] = new Array(m - 1).fill(false);
      const norms: { mx: number; my: number }[] = new Array(m - 1);
      for (let i = 0; i < m - 1; i++) {
        const a = worldPts[i];
        const b = worldPts[i + 1];
        const dx = b.x - a.x;
        const dy = b.y - a.y;
        const l = Math.hypot(dx, dy);
        if (l < 1e-4) {
          norms[i] = { mx: 0, my: 0 };
          continue;
        }
        // Left-edge outward normal is (-dy, dx)/l; right-edge outward normal is (dy, -dx)/l
        const mx = (-dy / l) * normalSign;
        const my = (dx / l) * normalSign;
        norms[i] = { mx, my };
        vis[i] = mx + my > 0.015;
      }
      for (let i = 0; i < m - 1; i++) {
        if (!vis[i]) continue;
        const { mx, my } = norms[i];
        const a = worldPts[i];
        const b = worldPts[i + 1];
        const shadeT = 0.5 + (mx - my) * 0.5;
        walls.push({
          botA: botPts[i],
          botB: botPts[i + 1],
          topB: topPts[i + 1],
          topA: topPts[i],
          fill: blendHexColor(leftColor, rightColor, shadeT),
          depth: (a.x + b.x + a.y + b.y) * 0.5,
          drawSilhouetteStart: i === 0 || !vis[i - 1],
          drawSilhouetteEnd: i === m - 2 || !vis[i + 1],
        });
      }
    };

    collectEdgeWalls(leftWorld, leftBot, leftTop, 1);
    collectEdgeWalls(rightWorld, rightBot, rightTop, -1);

    // Front-facing start cap (outward normal = -T[0])
    if (-(sp[0].tx + sp[0].ty) > 0.015) {
      const mx = -sp[0].tx;
      const my = -sp[0].ty;
      walls.push({
        botA: leftBot[0],
        botB: rightBot[0],
        topB: rightTop[0],
        topA: leftTop[0],
        fill: blendHexColor(leftColor, rightColor, 0.5 + (mx - my) * 0.5),
        depth: sp[0].x + sp[0].y,
        drawSilhouetteStart: true,
        drawSilhouetteEnd: true,
      });
    }
    // Front-facing end cap (outward normal = +T[m-1])
    if (sp[m - 1].tx + sp[m - 1].ty > 0.015) {
      const mx = sp[m - 1].tx;
      const my = sp[m - 1].ty;
      walls.push({
        botA: leftBot[m - 1],
        botB: rightBot[m - 1],
        topB: rightTop[m - 1],
        topA: leftTop[m - 1],
        fill: blendHexColor(leftColor, rightColor, 0.5 + (mx - my) * 0.5),
        depth: sp[m - 1].x + sp[m - 1].y,
        drawSilhouetteStart: true,
        drawSilhouetteEnd: true,
      });
    }

    walls.sort((w1, w2) => w1.depth - w2.depth);

    ctx.save();
    for (const w of walls) {
      ctx.beginPath();
      ctx.moveTo(w.botA.x, w.botA.y);
      ctx.lineTo(w.botB.x, w.botB.y);
      ctx.lineTo(w.topB.x, w.topB.y);
      ctx.lineTo(w.topA.x, w.topA.y);
      ctx.closePath();
      ctx.fillStyle = w.fill;
      ctx.fill();
      // Sub-pixel same-color stroke seals anti-aliased hairline gaps between adjacent curve slices
      ctx.strokeStyle = w.fill;
      ctx.lineWidth = 0.65;
      ctx.stroke();
    }
    // Crisp continuous bottom skirt outline & silhouette edges only (zero internal slice seams!)
    ctx.strokeStyle = edgeStroke;
    ctx.lineWidth = isHovered ? 1.55 : 0.95;
    ctx.lineCap = "round";
    ctx.beginPath();
    for (const w of walls) {
      ctx.moveTo(w.botA.x, w.botA.y);
      ctx.lineTo(w.botB.x, w.botB.y);
      if (w.drawSilhouetteStart) {
        ctx.moveTo(w.botA.x, w.botA.y);
        ctx.lineTo(w.topA.x, w.topA.y);
      }
      if (w.drawSilhouetteEnd) {
        ctx.moveTo(w.botB.x, w.botB.y);
        ctx.lineTo(w.topB.x, w.topB.y);
      }
    }
    ctx.stroke();
    ctx.restore();

    // Pass 3: ONE single continuous seamless top deck ribbon polygon (zero overlapped seams!)
    ctx.save();
    ctx.beginPath();
    ctx.moveTo(leftTop[0].x, leftTop[0].y);
    for (let i = 1; i < m; i++) ctx.lineTo(leftTop[i].x, leftTop[i].y);
    for (let i = m - 1; i >= 0; i--) ctx.lineTo(rightTop[i].x, rightTop[i].y);
    ctx.closePath();
    ctx.fillStyle = topColor;
    ctx.fill();
    ctx.strokeStyle = edgeStroke;
    ctx.lineWidth = isHovered ? 1.8 : 1.05;
    ctx.lineJoin = "round";
    ctx.stroke();
    ctx.restore();

    if (hitPoly.length === 0) {
      // Compact hit-test polygon sampling every few vertices along the ribbon outline
      const step = Math.max(1, Math.floor(m / 18));
      const poly: Pt[] = [];
      for (let i = 0; i < m; i += step) poly.push(leftTop[i]);
      if ((m - 1) % step !== 0) poly.push(leftTop[m - 1]);
      for (let i = m - 1; i >= 0; i -= step) poly.push(rightTop[i]);
      if ((m - 1) % step !== 0) poly.push(rightTop[0]);
      hitPoly = poly;
    }

    // Pass 4: Continuous curved side & center rails (one unbroken stroked curve per rail!)
    ctx.save();
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    const railOff = Math.max(0.18, halfW - 0.16);
    const drawCurvedRail = (
      side: 1 | -1 | 0,
      offset: number,
      dash: number[],
      color: string,
      widthPx: number
    ) => {
      ctx.beginPath();
      for (let i = 0; i < m; i++) {
        const s = sp[i];
        const xy = side === 0 ? { x: s.x, y: s.y } : sampleOffsetXY(s, side, offset);
        const p = toScreen(xy.x, xy.y, s.z + bedH + 0.03);
        if (i === 0) ctx.moveTo(p.x, p.y);
        else ctx.lineTo(p.x, p.y);
      }
      ctx.setLineDash(dash);
      ctx.strokeStyle = color;
      ctx.lineWidth = widthPx;
      ctx.stroke();
      ctx.setLineDash([]);
    };

    const railAccent = activeFlow ? pal.top : "rgba(226, 232, 240, 0.72)";
    if (belt.rail_style === "solid") {
      drawCurvedRail(1, railOff, [], pal.stroke, 1.8);
      drawCurvedRail(-1, railOff, [], pal.stroke, 1.8);
      drawCurvedRail(1, railOff * 0.72, [], railAccent, 0.9);
      drawCurvedRail(-1, railOff * 0.72, [], railAccent, 0.9);
    } else if (belt.rail_style === "dotted") {
      drawCurvedRail(1, railOff, [], pal.stroke, 1.3);
      drawCurvedRail(-1, railOff, [], pal.stroke, 1.3);
      drawCurvedRail(0, 0, [2.2, 4.2], railAccent, 1.6);
    } else if (belt.rail_style === "dashed") {
      drawCurvedRail(1, railOff, [6, 4], pal.top, 1.8);
      drawCurvedRail(-1, railOff, [6, 4], pal.top, 1.8);
    } else {
      drawCurvedRail(1, railOff, [], "#64748b", 1.3);
      drawCurvedRail(-1, railOff, [], "#64748b", 1.3);
    }

    // Pass 5: Arc-length-uniform chevrons that rotate smoothly around every curved elbow!
    const spacing = belt.chevron_style === "double" ? 2.1 : 1.85;
    const phase = activeFlow ? (phaseTimeMs * 0.0028) % spacing : 0.45;
    ctx.strokeStyle = isChute
      ? "rgba(71, 85, 105, 0.52)"
      : activeFlow
        ? "rgba(248, 250, 252, 0.78)"
        : "rgba(248, 250, 252, 0.36)";
    ctx.lineWidth = isChute ? 1.1 : 1.45;

    const spanStartDist = sp[0].dist;
    const spanEndDist = sp[m - 1].dist;
    const chevHalf = halfW * 0.56;
    const chevDepth = 0.34;
    const firstK = Math.ceil((spanStartDist + 0.55 - phase) / spacing);

    for (let k = firstK; ; k++) {
      const d = phase + k * spacing;
      if (d > spanEndDist - 0.45) break;
      if (d < spanStartDist + 0.45) continue;

      const strokeChevronAt = (distPos: number) => {
        if (distPos < spanStartDist + 0.2 || distPos > spanEndDist - 0.2) return;
        const cs = sampleSmoothedBelt(sp, distPos);
        const topZ = cs.z + bedH + 0.03;
        const tip = toScreen(cs.x + cs.tx * chevDepth, cs.y + cs.ty * chevDepth, topZ);
        const wingL = toScreen(
          cs.x - cs.tx * chevDepth * 0.65 + cs.nx * chevHalf,
          cs.y - cs.ty * chevDepth * 0.65 + cs.ny * chevHalf,
          topZ
        );
        const wingR = toScreen(
          cs.x - cs.tx * chevDepth * 0.65 - cs.nx * chevHalf,
          cs.y - cs.ty * chevDepth * 0.65 - cs.ny * chevHalf,
          topZ
        );
        ctx.beginPath();
        ctx.moveTo(wingL.x, wingL.y);
        ctx.lineTo(tip.x, tip.y);
        ctx.lineTo(wingR.x, wingR.y);
        ctx.stroke();
      };

      strokeChevronAt(d);
      if (belt.chevron_style === "double") {
        strokeChevronAt(d - 0.46);
      } else if (belt.chevron_style === "bracketed") {
        const cs = sampleSmoothedBelt(sp, d);
        const topZ = cs.z + bedH + 0.03;
        for (const side of [-1, 1]) {
          const b0 = toScreen(
            cs.x - cs.tx * 0.25 + cs.nx * (chevHalf * 1.15 * side),
            cs.y - cs.ty * 0.25 + cs.ny * (chevHalf * 1.15 * side),
            topZ
          );
          const b1 = toScreen(
            cs.x + cs.tx * 0.28 + cs.nx * (chevHalf * 1.15 * side),
            cs.y + cs.ty * 0.28 + cs.ny * (chevHalf * 1.15 * side),
            topZ
          );
          ctx.beginPath();
          ctx.moveTo(b0.x, b0.y);
          ctx.lineTo(b1.x, b1.y);
          ctx.stroke();
        }
      }
    }
    ctx.restore();
  }

  // Place stencil pill on the last straight segment >= 3.4 cells (keeps shared-spine project labels on their own spur!)
  if (belt.label && pts.length >= 2 && zoom >= 0.52) {
    let labelMid: IsoCoord | null = null;
    for (let i = pts.length - 2; i >= 0; i--) {
      const a = pts[i];
      const b = pts[i + 1];
      if (Math.hypot(b.x - a.x, b.y - a.y) >= 3.4) {
        labelMid = {
          x: (a.x + b.x) * 0.5,
          y: (a.y + b.y) * 0.5,
          z: Math.max(a.z, b.z),
        };
        break;
      }
    }
    if (!labelMid && totalLen >= 2.2) {
      const sMid = sampleSmoothedBelt(samples, totalLen * 0.5);
      labelMid = { x: sMid.x, y: sMid.y, z: sMid.z };
    }
    if (labelMid) {
      const mid = toScreen(labelMid.x, labelMid.y, labelMid.z + bedH + 0.35);
      const idleFg = belt.palette === "dark" ? pal.stroke : pal.text;
      drawRoundedPill(
        ctx,
        mid.x,
        mid.y,
        belt.label,
        activeFlow ? pal.stroke : "#ffffff",
        activeFlow ? "#ffffff" : idleFg,
        pal.stroke,
        zoom * 0.92
      );
    }
  }

  return hitPoly;
}

function dirVector(dir: IsoDir): { dx: number; dy: number } {
  switch (dir) {
    case "pos_x":
      return { dx: 1, dy: 0 };
    case "neg_x":
      return { dx: -1, dy: 0 };
    case "pos_y":
      return { dx: 0, dy: 1 };
    case "neg_y":
      return { dx: 0, dy: -1 };
  }
}

/**
 * Draw a reusable factory Output or Input Port Dock with metallic rollers, facing arrow & stencil.
 */
export function drawPortDock(
  ctx: CanvasRenderingContext2D,
  toScreen: (x: number, y: number, z: number) => Pt,
  dock: Extract<RenderPrimitive, { kind: "port_dock" }>,
  pal: ConveyorPaletteStyle,
  ox: number,
  oy: number,
  oz: number,
  now: number,
  zoom: number,
  isHovered: boolean,
  arrivingPulse: boolean
): Pt[] {
  const x = dock.x + ox;
  const y = dock.y + oy;
  const z = dock.z + oz;
  const h = 0.52;
  const isStub = dock.stencil.startsWith("+");

  const poly = drawSlab3D(
    ctx,
    toScreen,
    x,
    y,
    z,
    dock.w,
    dock.d,
    h,
    arrivingPulse ? pal.top : isStub ? "#f8fafc" : "#f1f5f9",
    "#cbd5e1",
    "#e2e8f0",
    isHovered ? "#2563eb" : arrivingPulse || dock.active ? pal.stroke : "#64748b",
    arrivingPulse || isHovered ? 2.0 : 1.25
  );

  const topZ = z + h + 0.03;
  ctx.save();
  // Metallic conveyor roller bars across the dock surface
  const v = dirVector(dock.facing);
  const horizontalRoll = Math.abs(v.dx) > 0;
  ctx.strokeStyle = "rgba(100, 116, 139, 0.45)";
  ctx.lineWidth = 1.15;
  for (let r = 1; r <= 3; r++) {
    const frac = r / 4;
    const p0 = horizontalRoll
      ? toScreen(x + dock.w * frac, y + 0.25, topZ)
      : toScreen(x + 0.25, y + dock.d * frac, topZ);
    const p1 = horizontalRoll
      ? toScreen(x + dock.w * frac, y + dock.d - 0.25, topZ)
      : toScreen(x + dock.w - 0.25, y + dock.d * frac, topZ);
    ctx.beginPath();
    ctx.moveTo(p0.x, p0.y);
    ctx.lineTo(p1.x, p1.y);
    ctx.stroke();
  }

  // Dock-capture pulse ring when a parcel arrives or enters
  if (arrivingPulse) {
    const baseAlpha = ctx.globalAlpha;
    const p = (now * 0.004) % 1;
    const c = toScreen(x + dock.w * 0.5, y + dock.d * 0.5, topZ + 0.1);
    ctx.beginPath();
    ctx.ellipse(c.x, c.y, (10 + p * 14) * zoom, (6 + p * 8) * zoom, 0, 0, Math.PI * 2);
    ctx.strokeStyle = pal.stroke;
    ctx.globalAlpha = baseAlpha * (1 - p) * 0.85;
    ctx.lineWidth = 2.2;
    ctx.stroke();
    ctx.globalAlpha = baseAlpha;
  }

  // Crisp stencil tag centered on dock
  if (zoom >= 0.5) {
    const c = toScreen(x + dock.w * 0.5, y + dock.d * 0.5, topZ + 0.14);
    const idleFg = dock.palette === "dark" ? pal.stroke : pal.text;
    drawRoundedPill(
      ctx,
      c.x,
      c.y,
      dock.stencil,
      arrivingPulse ? pal.stroke : "#ffffff",
      arrivingPulse ? "#ffffff" : idleFg,
      pal.stroke,
      zoom * 0.86
    );
  }
  ctx.restore();
  return poly;
}

/**
 * Draw the deterministic mechanical Router Splitter Hub (turntable + code emblem + rotating diverter vane).
 * Never displays a green LLM box — depicts the already-resolved route decision as crisp code routing.
 */
export function drawSplitterHub(
  ctx: CanvasRenderingContext2D,
  toScreen: (x: number, y: number, z: number) => Pt,
  hub: Extract<RenderPrimitive, { kind: "splitter_hub" }>,
  palettes: Record<IsoPalette, ConveyorPaletteStyle>,
  activeExitId: string | null,
  ox: number,
  oy: number,
  oz: number,
  zoom: number,
  isHovered: boolean
): Pt[] {
  const x = hub.x + ox;
  const y = hub.y + oy;
  const z = hub.z + oz;
  const h = 0.62;

  // Main architectural mechanical base (slate steel — clearly NOT an LLM building)
  const poly = drawSlab3D(
    ctx,
    toScreen,
    x,
    y,
    z,
    hub.w,
    hub.d,
    h,
    "#e2e8f0",
    "#475569",
    "#64748b",
    isHovered ? "#2563eb" : "#1e293b",
    isHovered ? 2.1 : 1.4
  );

  // Inner dark recessed turntable housing
  const inset = 0.45;
  drawSlab3D(
    ctx,
    toScreen,
    x + inset,
    y + inset,
    z + h,
    hub.w - inset * 2,
    hub.d - inset * 2,
    0.22,
    "#334155",
    "#0f172a",
    "#1e293b",
    "#0f172a",
    1.0
  );

  const cx = x + hub.w * 0.5;
  const cy = y + hub.d * 0.5;
  const topZ = z + h + 0.25;
  const centerPt = toScreen(cx, cy, topZ);

  ctx.save();
  // Turntable circular track ring in iso projection
  ctx.beginPath();
  const ringR = Math.min(hub.w, hub.d) * 0.34;
  for (let i = 0; i <= 24; i++) {
    const a = (i / 24) * Math.PI * 2;
    const pt = toScreen(cx + Math.cos(a) * ringR, cy + Math.sin(a) * ringR, topZ);
    if (i === 0) ctx.moveTo(pt.x, pt.y);
    else ctx.lineTo(pt.x, pt.y);
  }
  ctx.closePath();
  ctx.fillStyle = "#1e293b";
  ctx.fill();
  ctx.strokeStyle = "#94a3b8";
  ctx.lineWidth = 1.4;
  ctx.stroke();

  // Compute physical diverter vane target from activeExitId
  const activeExit: SplitterExit | undefined =
    hub.exits.find((e) => e.id === activeExitId) ?? hub.exits[0];
  if (activeExit) {
    const ex = x + activeExit.offset_x;
    const ey = y + activeExit.offset_y;
    const dx = ex - cx;
    const dy = ey - cy;
    const len = Math.max(1e-6, Math.hypot(dx, dy));
    const ux = dx / len;
    const uy = dy / len;
    const activePal = palettes[activeExit.palette];

    // Mechanical diverter guide arm pointing cleanly into the active branch exit
    const tailPt = toScreen(cx - ux * 0.55, cy - uy * 0.55, topZ + 0.08);
    const tipPt = toScreen(cx + ux * (ringR + 0.45), cy + uy * (ringR + 0.45), topZ + 0.08);
    ctx.beginPath();
    ctx.moveTo(tailPt.x, tailPt.y);
    ctx.lineTo(tipPt.x, tipPt.y);
    ctx.strokeStyle = activeExitId ? activePal.top : "#cbd5e1";
    ctx.lineWidth = Math.max(3.2, 4.2 * zoom);
    ctx.lineCap = "round";
    ctx.stroke();

    ctx.beginPath();
    ctx.moveTo(tailPt.x, tailPt.y);
    ctx.lineTo(tipPt.x, tipPt.y);
    ctx.strokeStyle = activeExitId ? activePal.stroke : "#64748b";
    ctx.lineWidth = Math.max(1.6, 2.0 * zoom);
    ctx.stroke();

    // Pointer arrowhead on diverter blade
    const ang = Math.atan2(tipPt.y - tailPt.y, tipPt.x - tailPt.x);
    const head = Math.max(5.5, 7 * zoom);
    ctx.fillStyle = activeExitId ? activePal.top : "#e2e8f0";
    ctx.beginPath();
    ctx.moveTo(tipPt.x, tipPt.y);
    ctx.lineTo(tipPt.x - head * Math.cos(ang - 0.5), tipPt.y - head * Math.sin(ang - 0.5));
    ctx.lineTo(tipPt.x - head * Math.cos(ang + 0.5), tipPt.y - head * Math.sin(ang + 0.5));
    ctx.closePath();
    ctx.fill();
  }

  // Center pivot hub cap (`{}` deterministic code emblem — explicitly NOT an LLM!)
  ctx.beginPath();
  ctx.arc(centerPt.x, centerPt.y, Math.max(5.5, 7.2 * zoom), 0, Math.PI * 2);
  ctx.fillStyle = "#f8fafc";
  ctx.fill();
  ctx.strokeStyle = "#0f172a";
  ctx.lineWidth = 1.5;
  ctx.stroke();
  ctx.fillStyle = "#0f172a";
  ctx.font = `800 ${Math.max(7.5, 8.8 * zoom)}px ui-monospace, SFMono-Regular, Menlo, monospace`;
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText("{}", centerPt.x, centerPt.y + 0.5);

  // Typed exit port stencils around the splitter perimeter
  if (zoom >= 0.52) {
    for (const exit of hub.exits) {
      const ep = palettes[exit.palette];
      const isLit = exit.id === activeExitId;
      const px = x + exit.offset_x + (exit.offset_x > hub.w * 0.5 ? -0.35 : exit.offset_x < hub.w * 0.5 ? 0.35 : 0);
      const py = y + exit.offset_y + (exit.offset_y > hub.d * 0.5 ? -0.35 : exit.offset_y < hub.d * 0.5 ? 0.35 : 0);
      const pt = toScreen(px, py, topZ + 0.25);
      const idleFg = exit.palette === "dark" ? ep.stroke : ep.text;
      drawRoundedPill(
        ctx,
        pt.x,
        pt.y,
        exit.stencil,
        isLit ? ep.stroke : "#ffffff",
        isLit ? "#ffffff" : idleFg,
        ep.stroke,
        zoom * 0.78
      );
    }
  }

  ctx.restore();
  return poly;
}

/**
 * Draw one small routed batch block riding the conveyor with non-color silhouette + glyph cues.
 */
export function drawConveyorParcel(
  ctx: CanvasRenderingContext2D,
  toScreen: (x: number, y: number, z: number) => Pt,
  parcel: Extract<RenderPrimitive, { kind: "conveyor_parcel" }>,
  pal: ConveyorPaletteStyle,
  pos: IsoCoord,
  scale: number,
  opacity: number,
  zoom: number,
  isHovered: boolean,
  isSelected: boolean
): Pt[] {
  if (opacity <= 0.02 || scale <= 0.05) return [];

  // Distinct 3D proportions per ParcelShape (sized boldly to read cleanly at wide fit zoom)
  const dims: Record<ParcelShape, { w: number; d: number; h: number }> = {
    bundle: { w: 1.96, d: 1.74, h: 1.18 },
    reply: { w: 1.78, d: 1.56, h: 1.02 },
    ticket: { w: 1.72, d: 1.46, h: 1.05 },
    pill: { w: 1.56, d: 1.56, h: 0.96 },
    parcel: { w: 1.64, d: 1.64, h: 1.02 },
    chip: { w: 1.32, d: 1.24, h: 0.46 },
    loupe: { w: 1.6, d: 1.48, h: 0.94 },
  };
  const base = dims[parcel.shape];
  const w = base.w * scale;
  const d = base.d * scale;
  const h = base.h * scale;
  const x = pos.x - w * 0.5;
  const y = pos.y - d * 0.5;
  const z = pos.z;

  ctx.save();
  ctx.globalAlpha *= opacity;

  // Grounded contact shadow on the belt directly under the block
  const sh0 = toScreen(x + 0.08, y + 0.08, Math.max(0.46, z - 0.1));
  const sh1 = toScreen(x + w + 0.08, y + 0.08, Math.max(0.46, z - 0.1));
  const sh2 = toScreen(x + w + 0.08, y + d + 0.08, Math.max(0.46, z - 0.1));
  const sh3 = toScreen(x + 0.08, y + d + 0.08, Math.max(0.46, z - 0.1));
  drawQuad(ctx, [sh0, sh1, sh2, sh3], "rgba(15, 23, 42, 0.28)");

  const stroke = isHovered || isSelected ? "#1d4ed8" : pal.stroke;
  const lw = isHovered || isSelected ? 2.1 : 1.35;

  let poly: Pt[];
  if (parcel.shape === "bundle") {
    // Stacked multi-message bundle silhouette: lower history-blue message layer + upper burst layer
    // bound together with a crimson cutoff strap echoing the `✂` History Stack cutoff plane!
    const hBot = h * 0.48;
    const hTop = h - hBot;
    drawSlab3D(
      ctx,
      toScreen,
      x,
      y,
      z,
      w,
      d,
      hBot,
      "#dbeafe",
      "#60a5fa",
      "#93c5fd",
      "#1d4ed8",
      lw * 0.9
    );
    poly = drawSlab3D(
      ctx,
      toScreen,
      x,
      y,
      z + hBot,
      w,
      d,
      hTop,
      pal.top,
      pal.left,
      pal.right,
      stroke,
      lw
    );

    // Bold crimson/amber cutoff binding strap wrapped over top & front faces
    const strapFill = parcel.palette === "red" ? "#991b1b" : "#dc2626";
    const s0 = x + w * 0.37;
    const s1 = x + w * 0.63;
    const topZStrap = z + h + 0.015;
    // Top strap ribbon
    drawQuad(
      ctx,
      [
        toScreen(s0, y, topZStrap),
        toScreen(s1, y, topZStrap),
        toScreen(s1, y + d, topZStrap),
        toScreen(s0, y + d, topZStrap),
      ],
      strapFill
    );
    // Front-left (+y) vertical strap wrap locking both stacked layers together
    drawQuad(
      ctx,
      [
        toScreen(s0, y + d, z),
        toScreen(s1, y + d, z),
        toScreen(s1, y + d, z + h),
        toScreen(s0, y + d, z + h),
      ],
      strapFill
    );
    // Perpendicular side strap accent on front-right (+x) wall
    const r0 = y + d * 0.38;
    const r1 = y + d * 0.62;
    drawQuad(
      ctx,
      [
        toScreen(x + w, r0, z),
        toScreen(x + w, r1, z),
        toScreen(x + w, r1, z + h),
        toScreen(x + w, r0, z + h),
      ],
      strapFill
    );

    const centerTop = toScreen(pos.x, pos.y, topZStrap + 0.06);
    const labelText = parcel.sub_glyph ? `${parcel.glyph} ${parcel.sub_glyph}` : parcel.glyph;
    drawRoundedPill(
      ctx,
      centerTop.x,
      centerTop.y,
      labelText,
      "#ffffff",
      pal.text,
      stroke,
      zoom * 0.88 * scale
    );

    ctx.restore();
    return poly;
  }

  if (parcel.shape === "reply") {
    // Outgoing Chat Reply box from Shared Outbound Chat Bus -> History Stack:
    // Clean emerald message prism + raised envelope flap lip + crisp white `a{seq}` chat pill!
    poly = drawSlab3D(ctx, toScreen, x, y, z, w, d, h, pal.top, pal.left, pal.right, stroke, lw);
    const topZReply = z + h + 0.015;
    // Envelope V-flap lines across top face (legible chat-message cue even in monochrome!)
    const fL = toScreen(x + 0.14 * scale, y + 0.14 * scale, topZReply);
    const fR = toScreen(x + w - 0.14 * scale, y + 0.14 * scale, topZReply);
    const fMid = toScreen(pos.x, pos.y + 0.16 * scale, topZReply);
    ctx.beginPath();
    ctx.moveTo(fL.x, fL.y);
    ctx.lineTo(fMid.x, fMid.y);
    ctx.lineTo(fR.x, fR.y);
    ctx.strokeStyle = stroke;
    ctx.lineWidth = 1.35;
    ctx.stroke();

    // Raised speech-bubble badge strip along front edge
    drawSlab3D(
      ctx,
      toScreen,
      x + 0.16 * scale,
      y + d - 0.34 * scale,
      z + h,
      w - 0.32 * scale,
      0.22 * scale,
      0.16 * scale,
      stroke,
      stroke,
      stroke,
      stroke,
      0.8
    );

    const centerTop = toScreen(pos.x, pos.y - 0.04 * scale, topZReply + 0.08);
    const labelText = parcel.sub_glyph ? `${parcel.glyph} ${parcel.sub_glyph}` : parcel.glyph;
    drawRoundedPill(
      ctx,
      centerTop.x,
      centerTop.y,
      labelText,
      "#ffffff",
      pal.text,
      stroke,
      zoom * 0.88 * scale
    );
    ctx.restore();
    return poly;
  }

  poly = drawSlab3D(ctx, toScreen, x, y, z, w, d, h, pal.top, pal.left, pal.right, stroke, lw);

  const topZ = z + h + 0.02;

  // Non-color silhouette adornments so each type is instantly recognizable even in grayscale!
  if (parcel.shape === "ticket") {
    // Raised front ticket header bar (Project work-ticket silhouette)
    drawSlab3D(
      ctx,
      toScreen,
      x + 0.08 * scale,
      y + 0.08 * scale,
      z + h,
      w - 0.16 * scale,
      0.28 * scale,
      0.18 * scale,
      pal.stroke,
      pal.stroke,
      pal.stroke,
      pal.stroke,
      0.8
    );
  } else if (parcel.shape === "pill") {
    // Double concentric top bevel ring (Q / General AI silhouette)
    const c = toScreen(pos.x, pos.y, topZ);
    ctx.beginPath();
    ctx.ellipse(c.x, c.y, 9.5 * scale * zoom, 5.6 * scale * zoom, 0, 0, Math.PI * 2);
    ctx.strokeStyle = pal.stroke;
    ctx.lineWidth = 1.25;
    ctx.stroke();
  } else if (parcel.shape === "parcel") {
    // Notched diamond + dashed inner rim (? Lookback silhouette)
    const m0 = toScreen(pos.x, y + 0.16 * scale, topZ);
    const m1 = toScreen(x + w - 0.16 * scale, pos.y, topZ);
    const m2 = toScreen(pos.x, y + d - 0.16 * scale, topZ);
    const m3 = toScreen(x + 0.16 * scale, pos.y, topZ);
    ctx.beginPath();
    ctx.setLineDash([3, 2]);
    ctx.moveTo(m0.x, m0.y);
    ctx.lineTo(m1.x, m1.y);
    ctx.lineTo(m2.x, m2.y);
    ctx.lineTo(m3.x, m3.y);
    ctx.closePath();
    ctx.strokeStyle = pal.stroke;
    ctx.lineWidth = 1.25;
    ctx.stroke();
    ctx.setLineDash([]);
  } else if (parcel.shape === "chip") {
    // Diagonal strike-through slash across fluff wafer
    const s0 = toScreen(x + 0.12 * scale, y + 0.12 * scale, topZ);
    const s1 = toScreen(x + w - 0.12 * scale, y + d - 0.12 * scale, topZ);
    ctx.beginPath();
    ctx.moveTo(s0.x, s0.y);
    ctx.lineTo(s1.x, s1.y);
    ctx.strokeStyle = pal.stroke;
    ctx.lineWidth = 1.6;
    ctx.stroke();
  }

  // Crisp high-contrast top-face glyph (+ optional intent sub-glyph)
  const centerTop = toScreen(pos.x, pos.y + (parcel.shape === "ticket" ? 0.14 * scale : 0), topZ + 0.04);
  const labelText = parcel.sub_glyph ? `${parcel.glyph}${parcel.sub_glyph}` : parcel.glyph;
  const fs = Math.max(9.5, Math.min(13.5, 11.8 * scale * zoom));
  ctx.font = `800 ${fs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillStyle = pal.text;
  ctx.fillText(labelText, centerTop.x, centerTop.y);

  ctx.restore();
  return poly;
}
