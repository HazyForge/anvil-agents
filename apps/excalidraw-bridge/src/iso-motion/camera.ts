// Camera shots blended in centre-point + log-zoom space, so pushes feel like a dolly move.

import { clamp01, easeInOutSine, lerp } from "./timeline";
import type { CameraShot, IsoMotionViewport, MotionCamera } from "./types";

export interface CameraSize {
  width: number;
  height: number;
}

function scaleAboutCentre(size: CameraSize, cam: MotionCamera, mul: number): MotionCamera {
  const cx = size.width / 2;
  const cy = size.height / 2;
  const wx = (cx - cam.panX) / cam.zoom;
  const wy = (cy - cam.panY) / cam.zoom;
  const zoom = cam.zoom * mul;
  return { zoom, panX: cx - wx * zoom, panY: cy - wy * zoom };
}

function blendCameras(size: CameraSize, a: MotionCamera, b: MotionCamera, p: number): MotionCamera {
  const cx = size.width / 2;
  const cy = size.height / 2;
  const aw = { x: (cx - a.panX) / a.zoom, y: (cy - a.panY) / a.zoom };
  const bw = { x: (cx - b.panX) / b.zoom, y: (cy - b.panY) / b.zoom };
  const zoom = Math.exp(lerp(Math.log(a.zoom), Math.log(b.zoom), p));
  return { zoom, panX: cx - lerp(aw.x, bw.x, p) * zoom, panY: cy - lerp(aw.y, bw.y, p) * zoom };
}

function resolveShot(
  vp: IsoMotionViewport,
  size: CameraSize,
  shot: CameraShot,
  holdSeconds: number
): MotionCamera | null {
  const drift = 1 + shot.drift * Math.max(0, holdSeconds);
  const target = shot.target;
  if (target.kind === "fit") {
    const fit = vp.computeFitCamera();
    return fit ? scaleAboutCentre(size, fit, target.zoomMul * drift) : null;
  }
  const cam =
    vp.computeNodeCamera(target.node, target.zoom * drift, target.fx, target.fy) ??
    (target.fallback
      ? vp.computeNodeCamera(target.fallback, target.zoom * drift, target.fx, target.fy)
      : null);
  if (cam) return cam;
  const fit = vp.computeFitCamera();
  return fit ? scaleAboutCentre(size, fit, drift) : null;
}

/** Camera at time `t` for a list of shots (each shot's move ends at its `at`). */
export function cameraAt(
  shots: CameraShot[],
  vp: IsoMotionViewport,
  size: CameraSize,
  t: number
): MotionCamera | null {
  if (shots.length === 0) return null;
  let idx = 0;
  for (let i = 0; i < shots.length; i++) {
    if (t >= shots[i].at - shots[i].move) idx = i;
  }
  const shot = shots[idx];
  if (t >= shot.at || idx === 0) return resolveShot(vp, size, shot, t - shot.at);
  const moveStart = shot.at - shot.move;
  const prev = shots[idx - 1];
  const from = resolveShot(vp, size, prev, moveStart - prev.at);
  const to = resolveShot(vp, size, shot, 0);
  if (!from || !to) return to ?? from;
  return blendCameras(size, from, to, easeInOutSine(clamp01((t - moveStart) / shot.move)));
}
