import type { IsoDir, RenderPrimitive } from "./types";

export interface Pt {
  x: number;
  y: number;
}

export interface BannerPaletteStyle {
  stroke: string;
  top: string;
  left: string;
  right: string;
  text: string;
  glow: string;
}

export type RoadsideBannerPrimitive = Extract<RenderPrimitive, { kind: "roadside_banner" }>;

type DrawBoxFn = (
  ctx: CanvasRenderingContext2D,
  toScreen: (x: number, y: number, z: number) => Pt,
  x: number,
  y: number,
  z: number,
  w: number,
  d: number,
  h: number,
  pal: BannerPaletteStyle,
  opacity: number,
  dashed: boolean,
  struck: boolean,
  faceLabel: string | undefined,
  isHovered: boolean,
  zoom: number
) => Pt[];

/**
 * Reusable 3D isometric roadside advert billboard / banner sign component.
 * Renders a concrete curb, twin steel support posts, an elevated 3D billboard housing,
 * a perspective-sheared poster face (`headline` + optional `subtitle` + signature ribbon),
 * and optional twin top floodlights. Supports both `pos_y` (south-facing along `+x` roads)
 * and `pos_x` (east-facing along `+y` roads) orientations on any platform.
 */
export function drawRoadsideBanner(
  ctx: CanvasRenderingContext2D,
  toScreen: (x: number, y: number, z: number) => Pt,
  drawIsoBox: DrawBoxFn,
  banner: RoadsideBannerPrimitive,
  ox: number,
  oy: number,
  animZ: number,
  framePal: BannerPaletteStyle,
  curbPal: BannerPaletteStyle,
  postPal: BannerPaletteStyle,
  isHovered: boolean,
  zoom: number
): Pt[] {
  const x = banner.x + ox;
  const y = banner.y + oy;
  const z = banner.z;
  const eastFacing = banner.facing === "pos_x" || banner.facing === "neg_x";

  const bw = eastFacing ? banner.d : banner.w;
  const bd = eastFacing ? banner.w : banner.d;
  const curbH = 0.22;
  const postW = 0.34;
  const postH = Math.max(0.45, banner.post_h - curbH);
  const boardZ = z + banner.post_h + animZ;

  // 1. Concrete roadside curb anchoring the twin posts
  const curbInset = Math.min(0.45, banner.w * 0.08);
  if (eastFacing) {
    drawIsoBox(
      ctx,
      toScreen,
      x - 0.05,
      y + curbInset,
      z,
      bw + 0.1,
      Math.max(1.2, bd - curbInset * 2),
      curbH,
      curbPal,
      0.95,
      false,
      false,
      undefined,
      false,
      zoom
    );
  } else {
    drawIsoBox(
      ctx,
      toScreen,
      x + curbInset,
      y - 0.05,
      z,
      Math.max(1.2, bw - curbInset * 2),
      bd + 0.1,
      curbH,
      curbPal,
      0.95,
      false,
      false,
      undefined,
      false,
      zoom
    );
  }

  // 2. Twin dark steel support posts (far post first for clean painter's depth)
  const postInset = Math.min(1.15, banner.w * 0.16);
  const postPositions: [number, number][] = eastFacing
    ? [
        [x + (bw - postW) * 0.5, y + postInset],
        [x + (bw - postW) * 0.5, y + bd - postInset - postW],
      ]
    : [
        [x + postInset, y + (bd - postW) * 0.5],
        [x + bw - postInset - postW, y + (bd - postW) * 0.5],
      ];
  for (const [px, py] of postPositions) {
    drawIsoBox(
      ctx,
      toScreen,
      px,
      py,
      z + curbH,
      postW,
      postW,
      postH + 0.08,
      postPal,
      0.98,
      false,
      false,
      undefined,
      false,
      zoom
    );
  }

  // 3. Elevated 3D billboard housing box
  const poly = drawIsoBox(
    ctx,
    toScreen,
    x,
    y,
    boardZ,
    bw,
    bd,
    banner.h,
    framePal,
    1.0,
    false,
    false,
    undefined,
    isHovered,
    zoom
  );

  // 4. Perspective-sheared advert poster painted directly onto the viewer-facing billboard plane
  const tl = eastFacing
    ? toScreen(x + bw, y, boardZ + banner.h)
    : toScreen(x, y + bd, boardZ + banner.h);
  const tr = eastFacing
    ? toScreen(x + bw, y + bd, boardZ + banner.h)
    : toScreen(x + bw, y + bd, boardZ + banner.h);
  const bl = eastFacing
    ? toScreen(x + bw, y, boardZ)
    : toScreen(x, y + bd, boardZ);

  const ux = tr.x - tl.x;
  const uy = tr.y - tl.y;
  const vx = bl.x - tl.x;
  const vy = bl.y - tl.y;
  const boardPxW = Math.hypot(ux, uy);
  const boardPxH = Math.hypot(vx, vy);

  if (boardPxW >= 18 && boardPxH >= 10) {
    ctx.save();
    ctx.transform(ux / boardPxW, uy / boardPxW, vx / boardPxH, vy / boardPxH, tl.x, tl.y);

    // Outer steel bezel + bright advert poster face
    const inset = Math.max(2, Math.min(4.5, 3 * zoom));
    ctx.fillStyle = "#1e293b";
    ctx.fillRect(0, 0, boardPxW, boardPxH);

    const px = inset;
    const py = inset;
    const pw = Math.max(4, boardPxW - inset * 2);
    const ph = Math.max(4, boardPxH - inset * 2);
    ctx.fillStyle = "#fffefb";
    ctx.fillRect(px, py, pw, ph);

    // Signature persona / platform accent ribbon across the top
    const barH = Math.max(3, ph * 0.24);
    ctx.fillStyle = banner.accent;
    ctx.fillRect(px, py, pw, barH);

    // Corner billboard rivets
    const rivetR = Math.max(1, Math.min(2, 1.3 * zoom));
    ctx.fillStyle = "#94a3b8";
    for (const [rx, ry] of [
      [px + rivetR * 2, py + ph - rivetR * 2],
      [px + pw - rivetR * 2, py + ph - rivetR * 2],
    ]) {
      ctx.beginPath();
      ctx.arc(rx, ry, rivetR, 0, Math.PI * 2);
      ctx.fill();
    }

    // Bold signboard headline (auto-fitted cleanly to billboard width)
    const headline = banner.headline.trim();
    const subtitle = (banner.subtitle ?? "").trim();
    const availW = Math.max(12, pw - 10);
    let headFs = Math.max(8, Math.min(18, ph * 0.36));
    ctx.font = `900 ${headFs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    const measured = ctx.measureText(headline).width;
    if (measured > availW && measured > 0) {
      headFs = Math.max(6.2, headFs * (availW / measured));
      ctx.font = `900 ${headFs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    }
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.fillStyle = "#0f172a";
    ctx.fillText(headline, px + pw * 0.5, py + barH + (ph - barH) * (subtitle ? 0.38 : 0.52));

    // Crisp secondary advert tagline beneath
    if (subtitle && boardPxH >= 18) {
      let subFs = Math.max(6.0, Math.min(11.5, ph * 0.2));
      ctx.font = `700 ${subFs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
      const subW = ctx.measureText(subtitle).width;
      if (subW > availW && subW > 0) {
        subFs = Math.max(5.2, subFs * (availW / subW));
        ctx.font = `700 ${subFs}px ui-monospace, SFMono-Regular, Menlo, monospace`;
      }
      ctx.fillStyle = banner.accent;
      ctx.fillText(subtitle, px + pw * 0.5, py + barH + (ph - barH) * 0.78);
    }

    ctx.restore();
  }

  // 5. Optional miniature roadside top lamps along the billboard rim
  if (banner.lamps) {
    ctx.save();
    for (const frac of [0.24, 0.76]) {
      const stemBase = eastFacing
        ? toScreen(x + bw * 0.5, y + bd * frac, boardZ + banner.h)
        : toScreen(x + bw * frac, y + bd * 0.5, boardZ + banner.h);
      const lampHead = eastFacing
        ? toScreen(x + bw + 0.25, y + bd * frac, boardZ + banner.h + 0.16)
        : toScreen(x + bw * frac, y + bd + 0.25, boardZ + banner.h + 0.16);
      ctx.strokeStyle = "#334155";
      ctx.lineWidth = Math.max(1.2, 1.5 * zoom);
      ctx.beginPath();
      ctx.moveTo(stemBase.x, stemBase.y);
      ctx.lineTo(lampHead.x, lampHead.y);
      ctx.stroke();

      ctx.fillStyle = "#fef08a";
      ctx.strokeStyle = "#1e293b";
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.arc(lampHead.x, lampHead.y, Math.max(2, 2.4 * zoom), 0, Math.PI * 2);
      ctx.fill();
      ctx.stroke();
    }
    ctx.restore();
  }

  return poly;
}
