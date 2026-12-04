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
  /** True while parcel is on the mixed trunk (before splitter). */
  onTrunk: boolean;
  /** True while parcel is on its destination branch belt (after splitter). */
  onBranch: boolean;
  /** True while parcel just arrived at or is entering the destination dock. */
  atDock: boolean;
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
    showcase: ShowcaseConveyorState | null;
  }
): EvaluatedParcel {
  const path = parcel.path;
  const { cum, total } = polyLengths(path);
  const splitIdx = Math.max(0, Math.min(path.length - 1, parcel.splitter_waypoint_index));
  const splitDist = cum[splitIdx] ?? 0;
  const dockPt = path[path.length - 1] ?? parcel.entry_target;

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
      onTrunk: false,
      onBranch: false,
      atDock: false,
    };
  }

  if (elapsedSec < beltDurSec) {
    const u = elapsedSec / Math.max(1e-6, beltDurSec);
    const dist = u * total;
    const pos = samplePolyline(path, cum, dist);
    const sDist = Math.abs(dist - splitDist);
    return {
      parcel,
      phase: "belt",
      pos,
      phaseProgress: u,
      scale: 1,
      opacity: 1,
      atSplitter: sDist < 3.4,
      splitterDist: sDist,
      onTrunk: dist <= splitDist + 0.8,
      onBranch: dist >= splitDist - 0.8,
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

/**
 * Draw a reusable orthogonal multi-segment isometric conveyor belt with non-color rail & chevron cues.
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

  // Sort segments back-to-front by centroid (x + y) so isometric depth is clean
  type Seg = { ax: number; ay: number; bx: number; by: number; z: number; idx: number };
  const segs: Seg[] = [];
  for (let i = 0; i < pts.length - 1; i++) {
    const a = pts[i];
    const b = pts[i + 1];
    if (Math.hypot(b.x - a.x, b.y - a.y) < 1e-3) continue;
    segs.push({ ax: a.x, ay: a.y, bx: b.x, by: b.y, z: a.z, idx: i });
  }
  const sortedSegs = [...segs].sort(
    (s1, s2) => s1.ax + s1.bx + s1.ay + s1.by - (s2.ax + s2.bx + s2.ay + s2.by)
  );

  let firstPoly: Pt[] = [];

  for (const s of sortedSegs) {
    const dx = s.bx - s.ax;
    const dy = s.by - s.ay;
    const horizX = Math.abs(dx) >= Math.abs(dy);
    const minX = horizX ? Math.min(s.ax, s.bx) - halfW * 0.65 : s.ax - halfW;
    const maxX = horizX ? Math.max(s.ax, s.bx) + halfW * 0.65 : s.ax + halfW;
    const minY = horizX ? s.ay - halfW : Math.min(s.ay, s.by) - halfW * 0.65;
    const maxY = horizX ? s.ay + halfW : Math.max(s.ay, s.by) + halfW * 0.65;

    const poly = drawSlab3D(
      ctx,
      toScreen,
      minX,
      minY,
      s.z,
      maxX - minX,
      maxY - minY,
      bedH,
      topColor,
      leftColor,
      rightColor,
      edgeStroke,
      isHovered ? 1.8 : 1.0
    );
    if (firstPoly.length === 0) firstPoly = poly;

    // Non-color rail patterns + direction-aware moving chevrons on top surface (z + bedH + 0.02)
    const len = Math.hypot(dx, dy);
    const ux = dx / len;
    const uy = dy / len;
    const px = -uy;
    const py = ux;
    const topZ = s.z + bedH + 0.03;

    ctx.save();
    // 1. Rail cues (distinguish Project / Q / ? / Fluff without relying solely on color)
    const railOff = halfW - 0.16;
    const drawRailLine = (offset: number, dash: number[], color: string, widthPx: number) => {
      const r0 = toScreen(s.ax + px * offset, s.ay + py * offset, topZ);
      const r1 = toScreen(s.bx + px * offset, s.by + py * offset, topZ);
      ctx.beginPath();
      ctx.setLineDash(dash);
      ctx.moveTo(r0.x, r0.y);
      ctx.lineTo(r1.x, r1.y);
      ctx.strokeStyle = color;
      ctx.lineWidth = widthPx;
      ctx.stroke();
      ctx.setLineDash([]);
    };

    const railAccent = activeFlow ? pal.top : "rgba(226, 232, 240, 0.72)";
    if (belt.rail_style === "solid") {
      drawRailLine(railOff, [], pal.stroke, 1.8);
      drawRailLine(-railOff, [], pal.stroke, 1.8);
      drawRailLine(railOff * 0.72, [], railAccent, 0.9);
      drawRailLine(-railOff * 0.72, [], railAccent, 0.9);
    } else if (belt.rail_style === "dotted") {
      drawRailLine(railOff, [], pal.stroke, 1.3);
      drawRailLine(-railOff, [], pal.stroke, 1.3);
      drawRailLine(0, [2.2, 4.2], railAccent, 1.6);
    } else if (belt.rail_style === "dashed") {
      drawRailLine(railOff, [6, 4], pal.top, 1.8);
      drawRailLine(-railOff, [6, 4], pal.top, 1.8);
    } else {
      // Chute: subtle slate side rails + cross grates
      drawRailLine(railOff, [], "#64748b", 1.3);
      drawRailLine(-railOff, [], "#64748b", 1.3);
    }

    // 2. Direction-aware animated chevrons (`Single`, `Double`, `Bracketed`)
    const spacing = belt.chevron_style === "double" ? 2.1 : 1.85;
    const phase = activeFlow ? ((phaseTimeMs * 0.0028) % spacing) : 0.45;
    ctx.strokeStyle = isChute
      ? "rgba(71, 85, 105, 0.52)"
      : activeFlow
        ? "rgba(248, 250, 252, 0.78)"
        : "rgba(248, 250, 252, 0.36)";
    ctx.lineWidth = isChute ? 1.1 : 1.45;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";

    const chevHalf = halfW * 0.56;
    const chevDepth = 0.34;
    for (let dist = phase + 0.5; dist < len - 0.4; dist += spacing) {
      const cx = s.ax + ux * dist;
      const cy = s.ay + uy * dist;

      const strokeChevron = (shift: number) => {
        const bx = cx + ux * shift;
        const by = cy + uy * shift;
        const tip = toScreen(bx + ux * chevDepth, by + uy * chevDepth, topZ);
        const wingL = toScreen(
          bx - ux * chevDepth * 0.65 + px * chevHalf,
          by - uy * chevDepth * 0.65 + py * chevHalf,
          topZ
        );
        const wingR = toScreen(
          bx - ux * chevDepth * 0.65 - px * chevHalf,
          by - uy * chevDepth * 0.65 - py * chevHalf,
          topZ
        );
        ctx.beginPath();
        ctx.moveTo(wingL.x, wingL.y);
        ctx.lineTo(tip.x, tip.y);
        ctx.lineTo(wingR.x, wingR.y);
        ctx.stroke();
      };

      strokeChevron(0);
      if (belt.chevron_style === "double") {
        strokeChevron(-0.46);
      } else if (belt.chevron_style === "bracketed") {
        // Side bracket ticks flanking the chevron (distinct ? Lookback visual signature)
        for (const side of [-1, 1]) {
          const b0 = toScreen(
            cx - ux * 0.25 + px * (chevHalf * 1.15 * side),
            cy - uy * 0.25 + py * (chevHalf * 1.15 * side),
            topZ
          );
          const b1 = toScreen(
            cx + ux * 0.28 + px * (chevHalf * 1.15 * side),
            cy + uy * 0.28 + py * (chevHalf * 1.15 * side),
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

  // Subtle stencil label pill on the primary straight run of each branch (skip tiny stubs so pills never crowd)
  if (belt.label && segs.length > 0 && zoom >= 0.52) {
    const longest = segs.reduce((best, cur) =>
      Math.hypot(cur.bx - cur.ax, cur.by - cur.ay) >
      Math.hypot(best.bx - best.ax, best.by - best.ay)
        ? cur
        : best
    );
    const longestLen = Math.hypot(longest.bx - longest.ax, longest.by - longest.ay);
    if (longestLen >= 3.8) {
      const mid = toScreen(
        (longest.ax + longest.bx) * 0.5,
        (longest.ay + longest.by) * 0.5,
        longest.z + bedH + 0.35
      );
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

  return firstPoly;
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
    const p = (now * 0.004) % 1;
    const c = toScreen(x + dock.w * 0.5, y + dock.d * 0.5, topZ + 0.1);
    ctx.beginPath();
    ctx.ellipse(c.x, c.y, (10 + p * 14) * zoom, (6 + p * 8) * zoom, 0, 0, Math.PI * 2);
    ctx.strokeStyle = pal.stroke;
    ctx.globalAlpha = (1 - p) * 0.85;
    ctx.lineWidth = 2.2;
    ctx.stroke();
    ctx.globalAlpha = 1;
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
  ctx.globalAlpha = opacity;

  // Grounded contact shadow on the belt directly under the block
  const sh0 = toScreen(x + 0.08, y + 0.08, Math.max(0.46, z - 0.1));
  const sh1 = toScreen(x + w + 0.08, y + 0.08, Math.max(0.46, z - 0.1));
  const sh2 = toScreen(x + w + 0.08, y + d + 0.08, Math.max(0.46, z - 0.1));
  const sh3 = toScreen(x + 0.08, y + d + 0.08, Math.max(0.46, z - 0.1));
  drawQuad(ctx, [sh0, sh1, sh2, sh3], "rgba(15, 23, 42, 0.28)");

  const stroke = isHovered || isSelected ? "#1d4ed8" : pal.stroke;
  const lw = isHovered || isSelected ? 2.1 : 1.35;
  const poly = drawSlab3D(ctx, toScreen, x, y, z, w, d, h, pal.top, pal.left, pal.right, stroke, lw);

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
