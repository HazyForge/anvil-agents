// Resolve spec targets to viewport (client) coordinates for the current frame.

import type { IsoMotionViewport, Pt, Rect, Target } from "./types";

export function toRect(r: DOMRect | null | undefined): Rect | null {
  return r ? { x: r.left, y: r.top, width: r.width, height: r.height } : null;
}

export function elementRect(selector: string): Rect | null {
  const r = document.querySelector(selector)?.getBoundingClientRect();
  return r && (r.width > 0 || r.height > 0) ? toRect(r) : null;
}

export function resolveTarget(
  target: Target,
  vp: IsoMotionViewport | null,
  canvas: Rect | null
): Pt | null {
  switch (target.kind) {
    case "canvas":
      return canvas
        ? { x: canvas.x + canvas.width * target.fx, y: canvas.y + canvas.height * target.fy }
        : null;
    case "dom": {
      const r = elementRect(target.selector);
      return r ? { x: r.x + r.width * (target.fx ?? 0.5), y: r.y + r.height * (target.fy ?? 0.5) } : null;
    }
    case "rangeThumb": {
      const el = document.querySelector<HTMLInputElement>(target.selector);
      if (!el) return null;
      const r = el.getBoundingClientRect();
      const min = Number(el.min || 0);
      const max = Number(el.max || 1);
      const p = (Number(el.value) - min) / Math.max(1, max - min);
      return { x: r.left + 8 + p * (r.width - 16), y: r.top + r.height / 2 };
    }
    case "node": {
      if (!vp || !canvas) return null;
      const r = vp.getNodeScreenRect(target.node);
      if (!r) return null;
      return {
        x: canvas.x + r.x + r.width * (target.fx ?? 0.5),
        y: canvas.y + r.y + r.height * (target.fy ?? 0.5),
      };
    }
    case "fsNode": {
      if (!vp || !canvas) return null;
      const p = vp.getFsNodeScreenPoint(target.projectId, target.path);
      return p ? { x: canvas.x + p.x, y: canvas.y + p.y } : null;
    }
  }
}
