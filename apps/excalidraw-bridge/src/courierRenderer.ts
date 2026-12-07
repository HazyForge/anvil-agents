// Live Anvil Packet Courier Bot sprite loader, mission choreographer, and
// pixel-crisp 8-direction isometric canvas renderer.
// Drives every `scene.courier_missions` entry emitted by Rust `IsoSceneEngine`
// (Global Scheduler & Shared Read-Only Agent Hall -> Project North Docking Pad `DOCK`).

import type { CourierMissionViz, IsoCoord } from "./types";
import type { ConveyorMotionMode } from "./conveyorRender";

export type CourierDirectionId = "S" | "SE" | "E" | "NE" | "N" | "NW" | "W" | "SW";
export type CourierCycleId = "walk" | "handoff" | "idle" | "patrol";

interface CourierFrameCoord {
  index: number;
  x: number;
  y: number;
  w: number;
  h: number;
}

interface CourierCycleRowMeta {
  atlasRow: number;
  sheetRow: number;
  y: number;
  sheetY: number;
  fps: number;
  frames: CourierFrameCoord[];
}

interface CourierCycleMeta {
  id: CourierCycleId;
  frameCount: number;
  baseFps: number;
  loop: boolean;
  rows: Record<CourierDirectionId, CourierCycleRowMeta>;
}

interface CourierAtlasMetadata {
  atlas: {
    url: string;
    cellWidth: number;
    cellHeight: number;
    footAnchor: { x: number; y: number };
  };
  cycles: Record<CourierCycleId, CourierCycleMeta>;
}

export interface LoadedCourierAtlas {
  meta: CourierAtlasMetadata;
  image: HTMLImageElement;
}

export interface EvaluatedCourierSprite {
  pos: IsoCoord;
  direction: CourierDirectionId;
  cycle: CourierCycleId;
  frameIndex: number;
  handoffPulse: number;
  dockTarget: IsoCoord;
  statusLabel: string;
  activeMotion: boolean;
}

const COURIER_ATLAS_JSON_URL = "/courier/anvil-courier-atlas.json";

const DIRECTION_VECTORS_8: { id: CourierDirectionId; isoX: number; isoY: number }[] = [
  { id: "S", isoX: 1, isoY: 1 },
  { id: "SE", isoX: 1, isoY: 0 },
  { id: "E", isoX: 1, isoY: -1 },
  { id: "NE", isoX: 0, isoY: -1 },
  { id: "N", isoX: -1, isoY: -1 },
  { id: "NW", isoX: -1, isoY: 0 },
  { id: "W", isoX: -1, isoY: 1 },
  { id: "SW", isoX: 0, isoY: 1 },
];

let cachedPromise: Promise<LoadedCourierAtlas> | null = null;
let cachedAtlas: LoadedCourierAtlas | null = null;

export function getLoadedCourierAtlasSync(): LoadedCourierAtlas | null {
  return cachedAtlas;
}

export function loadCourierAtlas(): Promise<LoadedCourierAtlas> {
  if (cachedPromise) return cachedPromise;
  cachedPromise = (async () => {
    const res = await fetch(COURIER_ATLAS_JSON_URL, { cache: "no-store" });
    if (!res.ok) {
      throw new Error(`Failed to load courier atlas metadata (${res.status})`);
    }
    const meta = (await res.json()) as CourierAtlasMetadata;
    const image = await new Promise<HTMLImageElement>((resolve, reject) => {
      const img = new Image();
      img.decoding = "sync";
      img.onload = () => resolve(img);
      img.onerror = () => reject(new Error(`Failed to load courier atlas image (${meta.atlas.url})`));
      img.src = meta.atlas.url;
    });
    const loaded: LoadedCourierAtlas = { meta, image };
    cachedAtlas = loaded;
    return loaded;
  })().catch((err) => {
    cachedPromise = null;
    throw err;
  });
  return cachedPromise;
}

export function isoVectorToDirection(
  isoDx: number,
  isoDy: number,
  fallback: CourierDirectionId = "SW"
): CourierDirectionId {
  const len = Math.hypot(isoDx, isoDy);
  if (len < 1e-4) return fallback;
  const sx = (isoDx - isoDy) * 0.8660254;
  const sy = (isoDx + isoDy) * 0.5;
  const sLen = Math.hypot(sx, sy) || 1;
  const ux = sx / sLen;
  const uy = sy / sLen;

  let bestId: CourierDirectionId = fallback;
  let bestDot = -Infinity;
  for (const d of DIRECTION_VECTORS_8) {
    const dsx = (d.isoX - d.isoY) * 0.8660254;
    const dsy = (d.isoX + d.isoY) * 0.5;
    const dLen = Math.hypot(dsx, dsy) || 1;
    const dot = ux * (dsx / dLen) + uy * (dsy / dLen);
    if (dot > bestDot) {
      bestDot = dot;
      bestId = d.id;
    }
  }
  return bestId;
}

/** Build a clean 3-waypoint orthogonal isometric floor corridor between origin and dock_stand. */
function buildCorridorWaypoints(from: IsoCoord, to: IsoCoord): IsoCoord[] {
  const dx = Math.abs(to.x - from.x);
  const dy = Math.abs(to.y - from.y);
  if (dx < 0.8 || dy < 0.8) {
    return [from, to];
  }
  const midY = (from.y + to.y) * 0.5;
  return [
    from,
    { x: from.x, y: midY, z: 0 },
    { x: to.x, y: midY, z: 0 },
    to,
  ];
}

function samplePolyline(
  pts: IsoCoord[],
  tRaw: number
): { pos: IsoCoord; dx: number; dy: number } {
  const t = Math.max(0, Math.min(1, tRaw));
  if (pts.length <= 1) {
    return { pos: pts[0] ?? { x: 0, y: 0, z: 0 }, dx: 0, dy: 1 };
  }
  const segLens: number[] = [];
  let total = 0;
  for (let i = 0; i < pts.length - 1; i++) {
    const l = Math.hypot(pts[i + 1].x - pts[i].x, pts[i + 1].y - pts[i].y);
    segLens.push(l);
    total += l;
  }
  if (total < 1e-4) {
    return { pos: pts[pts.length - 1], dx: 0, dy: 1 };
  }
  let targetDist = t * total;
  for (let i = 0; i < segLens.length; i++) {
    const segLen = segLens[i];
    if (targetDist <= segLen || i === segLens.length - 1) {
      const localT = segLen > 1e-4 ? Math.max(0, Math.min(1, targetDist / segLen)) : 1;
      const a = pts[i];
      const b = pts[i + 1];
      return {
        pos: {
          x: a.x + (b.x - a.x) * localT,
          y: a.y + (b.y - a.y) * localT,
          z: 0,
        },
        dx: b.x - a.x,
        dy: b.y - a.y,
      };
    }
    targetDist -= segLen;
  }
  const last = pts[pts.length - 1];
  const prev = pts[pts.length - 2];
  return { pos: last, dx: last.x - prev.x, dy: last.y - prev.y };
}

function shortMissionLabel(mission: CourierMissionViz, stage: "deliver" | "handoff" | "return" | "idle"): string {
  if (mission.trigger_reason === "standby" || !mission.project_id) {
    return "COURIER · READY";
  }
  const srcTag =
    mission.source_kind === "scheduler"
      ? "SCHED"
      : mission.source_kind === "timer"
        ? "TMR"
        : mission.source_kind === "agent"
          ? "AGENT"
          : "HOOK";
  const reqTag = mission.required_harness ? ` [${mission.required_harness}]` : "";
  if (stage === "deliver") return `${srcTag} → ${mission.project_id}${reqTag}`;
  if (stage === "handoff") return `DOCK HANDOFF · ${mission.project_id}${reqTag}`;
  if (stage === "return") return `RETURNING`;
  return `READY · ${srcTag}`;
}

const WALK_OUT_MS = 1650;
const HANDOFF_MS = 1050;
const RETURN_MS = 1450;
const TOTAL_MISSION_MS = WALK_OUT_MS + HANDOFF_MS + RETURN_MS;

export function evaluateCourierMission(
  mission: CourierMissionViz,
  now: number,
  launchMap: Map<string, number>,
  loaded: LoadedCourierAtlas,
  motionMode: ConveyorMotionMode
): EvaluatedCourierSprite {
  const { meta } = loaded;
  const reducedMotion = motionMode === "off";
  const missionKey = `${mission.id}@${mission.event_tick}`;
  const isStandby = mission.trigger_reason === "standby" || mission.event_tick === 0;

  // Idle standby courier parked at the Global Scheduler dispatch apron
  if (isStandby) {
    const dir: CourierDirectionId = "SW";
    const idleCycle = meta.cycles.idle;
    const fps = idleCycle.rows[dir]?.fps ?? idleCycle.baseFps ?? 6;
    const frameIndex = reducedMotion
      ? 0
      : Math.floor((now / 1000) * fps) % idleCycle.frameCount;
    return {
      pos: mission.origin,
      direction: dir,
      cycle: "idle",
      frameIndex,
      handoffPulse: 0,
      dockTarget: mission.dock_target,
      statusLabel: shortMissionLabel(mission, "idle"),
      activeMotion: false,
    };
  }

  // Static / reduced-motion deterministic evaluation directly from Rust `mission.phase`
  if (reducedMotion) {
    const fwdPts = buildCorridorWaypoints(mission.origin, mission.dock_stand);
    if (mission.phase === "handoff") {
      const dir = isoVectorToDirection(
        mission.dock_target.x - mission.dock_stand.x,
        mission.dock_target.y - mission.dock_stand.y,
        "SW"
      );
      return {
        pos: mission.dock_stand,
        direction: dir,
        cycle: "handoff",
        frameIndex: Math.min(4, meta.cycles.handoff.frameCount - 1),
        handoffPulse: 0.85,
        dockTarget: mission.dock_target,
        statusLabel: shortMissionLabel(mission, "handoff"),
        activeMotion: false,
      };
    }
    if (mission.phase === "returning") {
      const revPts = [...fwdPts].reverse();
      const s = samplePolyline(revPts, 0.55);
      return {
        pos: s.pos,
        direction: isoVectorToDirection(s.dx, s.dy, "NE"),
        cycle: "patrol",
        frameIndex: 2,
        handoffPulse: 0,
        dockTarget: mission.dock_target,
        statusLabel: shortMissionLabel(mission, "return"),
        activeMotion: false,
      };
    }
    return {
      pos: mission.origin,
      direction: "SW",
      cycle: "idle",
      frameIndex: 0,
      handoffPulse: 0,
      dockTarget: mission.dock_target,
      statusLabel: shortMissionLabel(mission, "idle"),
      activeMotion: false,
    };
  }

  // Live animated mission choreography when a delivery arrives or is stepped onto!
  if (mission.phase === "idle" && !launchMap.has(missionKey)) {
    const dir: CourierDirectionId = "SW";
    const idleCycle = meta.cycles.idle;
    const fps = idleCycle.rows[dir]?.fps ?? idleCycle.baseFps ?? 6;
    const frameIndex = Math.floor((now / 1000) * fps) % idleCycle.frameCount;
    return {
      pos: mission.origin,
      direction: dir,
      cycle: "idle",
      frameIndex,
      handoffPulse: 0,
      dockTarget: mission.dock_target,
      statusLabel: shortMissionLabel(mission, "idle"),
      activeMotion: false,
    };
  }

  let startAt = launchMap.get(missionKey);
  if (startAt === undefined) {
    // If we stepped directly onto a "returning" tick without seeing "handoff", start mid-return
    startAt = mission.phase === "returning" ? now - (WALK_OUT_MS + HANDOFF_MS) : now;
    launchMap.set(missionKey, startAt);
  }

  const ageMs = Math.max(0, now - startAt);
  const fwdPts = buildCorridorWaypoints(mission.origin, mission.dock_stand);

  // Phase 1: Walking out carrying the glowing packet from Scheduler / Agent Hall -> Project `DOCK`
  if (ageMs < WALK_OUT_MS) {
    const progress = ageMs / WALK_OUT_MS;
    const s = samplePolyline(fwdPts, progress);
    const dir = isoVectorToDirection(s.dx, s.dy, "SW");
    const walkCycle = meta.cycles.walk;
    const fps = walkCycle.rows[dir]?.fps ?? walkCycle.baseFps ?? 10;
    const frameIndex = Math.floor((ageMs / 1000) * fps) % walkCycle.frameCount;
    return {
      pos: s.pos,
      direction: dir,
      cycle: "walk",
      frameIndex,
      handoffPulse: 0,
      dockTarget: mission.dock_target,
      statusLabel: shortMissionLabel(mission, "deliver"),
      activeMotion: true,
    };
  }

  // Phase 2: Handing off parcel at the North Docking Pad (`DOCK`) with transfer pulse & arc
  if (ageMs < WALK_OUT_MS + HANDOFF_MS) {
    const localMs = ageMs - WALK_OUT_MS;
    const localT = localMs / HANDOFF_MS;
    const dir = isoVectorToDirection(
      mission.dock_target.x - mission.dock_stand.x,
      mission.dock_target.y - mission.dock_stand.y,
      "SW"
    );
    const handoffCycle = meta.cycles.handoff;
    const frameIndex = Math.min(
      handoffCycle.frameCount - 1,
      Math.floor(localT * handoffCycle.frameCount)
    );
    const pulse = Math.sin(localT * Math.PI);
    return {
      pos: mission.dock_stand,
      direction: dir,
      cycle: "handoff",
      frameIndex,
      handoffPulse: Math.max(0.15, pulse),
      dockTarget: mission.dock_target,
      statusLabel: shortMissionLabel(mission, "handoff"),
      activeMotion: true,
    };
  }

  // Phase 3: Walking back empty (`patrol`) to origin station
  if (ageMs < TOTAL_MISSION_MS) {
    const localMs = ageMs - WALK_OUT_MS - HANDOFF_MS;
    const progress = localMs / RETURN_MS;
    const revPts = [...fwdPts].reverse();
    const s = samplePolyline(revPts, progress);
    const dir = isoVectorToDirection(s.dx, s.dy, "NE");
    const patrolCycle = meta.cycles.patrol;
    const fps = patrolCycle.rows[dir]?.fps ?? patrolCycle.baseFps ?? 9;
    const frameIndex = Math.floor((localMs / 1000) * fps) % patrolCycle.frameCount;
    return {
      pos: s.pos,
      direction: dir,
      cycle: "patrol",
      frameIndex,
      handoffPulse: 0,
      dockTarget: mission.dock_target,
      statusLabel: shortMissionLabel(mission, "return"),
      activeMotion: true,
    };
  }

  // Phase 4: Back at origin standing idle
  const dir: CourierDirectionId = "SW";
  const idleCycle = meta.cycles.idle;
  const fps = idleCycle.rows[dir]?.fps ?? idleCycle.baseFps ?? 6;
  const frameIndex = Math.floor((now / 1000) * fps) % idleCycle.frameCount;
  return {
    pos: mission.origin,
    direction: dir,
    cycle: "idle",
    frameIndex,
    handoffPulse: 0,
    dockTarget: mission.dock_target,
    statusLabel: shortMissionLabel(mission, "idle"),
    activeMotion: false,
  };
}

export function drawLiveCourierSprite(
  ctx: CanvasRenderingContext2D,
  toScreen: (x: number, y: number, z: number) => { x: number; y: number },
  sprite: EvaluatedCourierSprite,
  loaded: LoadedCourierAtlas,
  camZoom: number
): void {
  const { meta, image } = loaded;
  const cycleMeta = meta.cycles[sprite.cycle];
  if (!cycleMeta) return;
  const rowMeta = cycleMeta.rows[sprite.direction];
  if (!rowMeta) return;
  const clampedFrame = Math.max(0, Math.min(rowMeta.frames.length - 1, sprite.frameIndex));
  const frame = rowMeta.frames[clampedFrame];

  const foot = toScreen(sprite.pos.x, sprite.pos.y, sprite.pos.z);
  const pixelScale = 1.08;
  const drawScale = Math.max(0.7, pixelScale * camZoom);
  const drawW = Math.round(frame.w * drawScale);
  const drawH = Math.round(frame.h * drawScale);
  const anchorOffsetX = meta.atlas.footAnchor.x * drawScale;
  const anchorOffsetY = meta.atlas.footAnchor.y * drawScale;
  const drawX = Math.round(foot.x - anchorOffsetX);
  const drawY = Math.round(foot.y - anchorOffsetY);

  ctx.save();

  // 1. Docking Pad handoff pulse & energy arc into `DOCK`
  if (sprite.handoffPulse > 0.01) {
    const sp = toScreen(sprite.dockTarget.x, sprite.dockTarget.y, sprite.dockTarget.z);
    const p = sprite.handoffPulse;
    const rx = (16 + (1 - p) * 24) * camZoom;
    const ry = rx * 0.56;
    ctx.save();
    ctx.beginPath();
    ctx.ellipse(sp.x, sp.y + 3 * camZoom, rx, ry, 0, 0, Math.PI * 2);
    ctx.strokeStyle = `rgba(34, 211, 238, ${(0.82 * p).toFixed(3)})`;
    ctx.lineWidth = Math.max(1.8, 3.0 * camZoom);
    ctx.stroke();

    const trayScreen = { x: foot.x, y: foot.y - 18 * drawScale };
    const midX = (trayScreen.x + sp.x) * 0.5;
    const midY = Math.min(trayScreen.y, sp.y) - 18 * camZoom;
    ctx.beginPath();
    ctx.moveTo(trayScreen.x, trayScreen.y);
    ctx.quadraticCurveTo(midX, midY, sp.x, sp.y);
    ctx.strokeStyle = `rgba(74, 222, 128, ${(0.8 * p).toFixed(3)})`;
    ctx.lineWidth = Math.max(1.8, 2.5 * camZoom);
    ctx.setLineDash([5, 3]);
    ctx.stroke();
    ctx.restore();
  }

  // 2. Grounded isometric contact shadow + status ring
  const shRx = Math.max(7, 13.5 * drawScale);
  const shRy = shRx * 0.55;
  const shY = foot.y + 1 * drawScale;
  ctx.beginPath();
  ctx.ellipse(foot.x, shY, shRx, shRy, 0, 0, Math.PI * 2);
  ctx.fillStyle = "rgba(15, 23, 42, 0.22)";
  ctx.fill();

  ctx.beginPath();
  ctx.ellipse(foot.x, shY, shRx * 1.15, shRy * 1.15, 0, 0, Math.PI * 2);
  ctx.strokeStyle =
    sprite.cycle === "handoff"
      ? "rgba(22, 163, 74, 0.68)"
      : sprite.cycle === "walk"
        ? "rgba(234, 88, 12, 0.56)"
        : "rgba(14, 116, 144, 0.45)";
  ctx.lineWidth = Math.max(1.1, 1.4 * camZoom);
  ctx.stroke();

  // 3. Pixel-crisp 8-dir sprite draw (nearest-neighbor)
  ctx.imageSmoothingEnabled = false;
  ctx.drawImage(
    image,
    frame.x,
    frame.y,
    frame.w,
    frame.h,
    drawX,
    drawY,
    drawW,
    drawH
  );

  // 4. Compact status callout chip above the Courier Bot
  if (sprite.statusLabel && camZoom >= 0.45) {
    const chipFont = Math.max(8.5, Math.min(10.5, Math.round(9.2 * Math.sqrt(Math.max(0.7, camZoom)))));
    ctx.font = `700 ${chipFont}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    const tw = ctx.measureText(sprite.statusLabel).width;
    const padX = 6;
    const bh = chipFont + 6;
    const bw = tw + padX * 2;
    const bx = Math.round(foot.x - bw * 0.5);
    const by = Math.round(drawY - bh + 4 * drawScale);

    ctx.fillStyle = "rgba(15, 23, 42, 0.86)";
    ctx.beginPath();
    ctx.roundRect(bx, by, bw, bh, 5);
    ctx.fill();
    ctx.strokeStyle =
      sprite.cycle === "handoff"
        ? "#4ade80"
        : sprite.cycle === "walk"
          ? "#fb923c"
          : "#38bdf8";
    ctx.lineWidth = 1;
    ctx.stroke();

    ctx.fillStyle = "#f8fafc";
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.fillText(sprite.statusLabel, foot.x, by + bh * 0.5 + 0.5);
  }

  ctx.restore();
}
