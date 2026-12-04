// Descriptive animation components. Each one is a pure render of frame data, so they can be
// used inside `IsoMotionOverlay` or composed by hand.

import React, { useSyncExternalStore } from "react";

import type {
  FrameCallout,
  FrameFlow,
  FrameLabel,
  FrameLeader,
  FrameRailStep,
  MotionFrame,
  MotionStore,
} from "./director";
import { highlightRust } from "./highlight";
import { clamp01, easeInOutCubic, easeOutBack, easeOutCubic } from "./timeline";
import type { ChapterCardSpec, Rect, TitleCardSpec } from "./types";

import "./iso-motion.css";

export const LEADER_COLOR = "#2563eb";

// ---------------------------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------------------------

/** Words rise in one after another, `age` seconds after the line appeared. */
export function RevealWords({ text, age }: { text: string; age: number }) {
  return (
    <>
      {text.split(" ").map((w, i) => {
        const p = easeOutCubic(clamp01((age - 0.05 - i * 0.03) / 0.3));
        return (
          <span key={`${w}-${i}`} style={{ opacity: p, transform: `translateY(${(1 - p) * 6}px)` }}>
            {w}{" "}
          </span>
        );
      })}
    </>
  );
}

/** Caption card pinned to the top-left of the canvas. */
export function Headline({
  canvas,
  caption,
}: {
  canvas: Rect;
  caption: NonNullable<MotionFrame["caption"]>;
}) {
  return (
    <div
      className="im-headline"
      style={{
        left: canvas.x + 28,
        top: canvas.y + 24,
        opacity: caption.opacity,
        transform: `translateY(${(1 - caption.opacity) * 8}px)`,
      }}
    >
      {caption.kicker && <div className="im-kicker">{caption.kicker}</div>}
      <div className="im-headline-text">
        <RevealWords text={caption.text} age={caption.age} />
      </div>
    </div>
  );
}

/** Centred subtitle sitting on `anchor` (its bottom edge). */
export function Subtitle({
  anchor,
  caption,
}: {
  anchor: { x: number; y: number };
  caption: NonNullable<MotionFrame["caption"]>;
}) {
  return (
    <div
      className="im-subtitle"
      style={{
        left: anchor.x,
        top: anchor.y,
        opacity: caption.opacity,
        transform: `translate(-50%, -100%) translateY(${(1 - caption.opacity) * 8}px)`,
      }}
    >
      {caption.kicker && <div className="im-subtitle-kicker">{caption.kicker}</div>}
      <div className="im-subtitle-text">
        <RevealWords text={caption.text} age={caption.age} />
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------------------------
// Leaders, labels, rings (SVG + DOM)
// ---------------------------------------------------------------------------------------------

/** Horizontal-tangent bezier from `from` to `to`, bending toward whichever side the target is on. */
export function leaderPath(l: FrameLeader) {
  const dx = l.to.x - l.from.x;
  const dir = dx >= 0 ? 1 : -1;
  const c1 = { x: l.from.x + dir * Math.max(40, Math.abs(dx) * 0.45), y: l.from.y };
  const c2 = { x: l.to.x - dir * Math.max(30, Math.abs(dx) * 0.25), y: l.to.y };
  return `M ${l.from.x} ${l.from.y} C ${c1.x} ${c1.y}, ${c2.x} ${c2.y}, ${l.to.x} ${l.to.y}`;
}

/** A leader that draws itself on (`progress` 0→1) and pulses where it lands. SVG child. */
export function Leader({
  leader,
  t,
  phase = 0,
  color = LEADER_COLOR,
  opacity = 1,
  origin = "dot",
}: {
  leader: FrameLeader;
  t: number;
  phase?: number;
  color?: string;
  opacity?: number;
  /** `dot` at the source end, or a pulsing `ring` (for a block on the canvas). */
  origin?: "dot" | "ring";
}) {
  const end = leader.progress;
  const pulse = (Math.sin(t * 6 + phase) + 1) / 2;
  return (
    <g opacity={opacity}>
      <path
        d={leaderPath(leader)}
        fill="none"
        stroke={color}
        strokeWidth={2.25}
        strokeLinecap="round"
        pathLength={1}
        strokeDasharray="1 1"
        strokeDashoffset={1 - end}
        filter="url(#im-glow)"
      />
      {origin === "dot" ? (
        <circle cx={leader.from.x} cy={leader.from.y} r={4} fill={color} opacity={Math.min(1, end * 4)} />
      ) : (
        <>
          <circle
            cx={leader.from.x}
            cy={leader.from.y}
            r={11 + pulse * 6}
            fill="none"
            stroke={color}
            strokeWidth={2}
            opacity={0.7}
          />
          <circle cx={leader.from.x} cy={leader.from.y} r={5} fill="#ffffff" stroke={color} strokeWidth={2.5} />
        </>
      )}
      {origin === "dot" && end > 0.98 && (
        <>
          <circle
            cx={leader.to.x}
            cy={leader.to.y}
            r={10 + pulse * 8}
            fill="none"
            stroke={color}
            strokeWidth={1.75}
            opacity={0.6 - pulse * 0.42}
          />
          <circle cx={leader.to.x} cy={leader.to.y} r={5.5} fill="#ffffff" stroke={color} strokeWidth={2.75} />
        </>
      )}
    </g>
  );
}

/** Glowing rounded ring around a DOM rect. SVG child. */
export function FocusRing({ rect, opacity, t }: { rect: Rect; opacity: number; t: number }) {
  return (
    <rect
      x={rect.x - 5}
      y={rect.y - 5}
      width={rect.width + 10}
      height={rect.height + 10}
      rx={15}
      fill="none"
      stroke={LEADER_COLOR}
      strokeWidth={2.5}
      opacity={opacity * (0.75 + 0.25 * Math.sin(t * 5))}
      filter="url(#im-glow)"
    />
  );
}

/** Expanding click / submit ripple. SVG child. */
export function Ripple({ x, y, age, strong }: MotionFrame["ripples"][number]) {
  return (
    <circle
      cx={x}
      cy={y}
      r={(strong ? 8 : 10) + age * (strong ? 26 : 34)}
      fill={strong ? "rgba(37,99,235,0.18)" : "none"}
      stroke={LEADER_COLOR}
      strokeWidth={strong ? 2 : 2.5}
      opacity={(1 - age) * 0.85}
    />
  );
}

/** Plain-language name pinned beside a part. */
export function PartLabel({ label, opacity }: { label: FrameLabel; opacity: number }) {
  const gap = 16;
  const lift = (1 - label.opacity) * 6;
  const { x, y } = label.at;
  const place: React.CSSProperties =
    label.side === "left"
      ? { left: x - gap, top: y, transform: `translate(-100%, -50%) translateX(${-lift}px)` }
      : label.side === "above"
        ? { left: x, top: y - gap, transform: `translate(-50%, -100%) translateY(${-lift}px)` }
        : label.side === "below"
          ? { left: x, top: y + gap, transform: `translate(-50%, 0) translateY(${lift}px)` }
          : { left: x + gap, top: y, transform: `translate(0, -50%) translateX(${lift}px)` };
  return (
    <div className="im-part-label" style={{ ...place, opacity: label.opacity * opacity }}>
      {label.text}
    </div>
  );
}

// ---------------------------------------------------------------------------------------------
// Spotlight, flows, stage rail
// ---------------------------------------------------------------------------------------------

/** Full-viewport dim with feathered, rounded holes over the focused parts. */
export function Spotlight({ spotlight }: { spotlight: NonNullable<MotionFrame["spotlight"]> }) {
  return (
    <svg className="im-spotlight" width="100%" height="100%">
      <defs>
        <filter id="im-spot-feather" x="-20%" y="-20%" width="140%" height="140%">
          <feGaussianBlur stdDeviation="12" />
        </filter>
        <mask id="im-spot-mask" maskUnits="userSpaceOnUse" x="0" y="0" width="100%" height="100%">
          <rect x="0" y="0" width="100%" height="100%" fill="#fff" />
          <g filter="url(#im-spot-feather)">
            {spotlight.holes.map((h, i) => (
              <rect
                key={i}
                x={h.rect.x}
                y={h.rect.y}
                width={h.rect.width}
                height={h.rect.height}
                rx={Math.min(28, h.rect.height / 3)}
                fill="#000"
                fillOpacity={h.alpha}
              />
            ))}
          </g>
        </mask>
      </defs>
      <rect
        x="0"
        y="0"
        width="100%"
        height="100%"
        fill="rgb(15, 23, 42)"
        opacity={spotlight.opacity}
        mask="url(#im-spot-mask)"
      />
    </svg>
  );
}

const quad = (f: FrameFlow, u: number) => {
  const a = (1 - u) * (1 - u);
  const b = 2 * (1 - u) * u;
  const c = u * u;
  return {
    x: a * f.from.x + b * f.control.x + c * f.to.x,
    y: a * f.from.y + b * f.control.y + c * f.to.y,
  };
};

/** Bowed arrow that draws on, then carries packets from `from` to `to`. SVG child. */
export function Flow({ flow }: { flow: FrameFlow }) {
  const d = `M ${flow.from.x} ${flow.from.y} Q ${flow.control.x} ${flow.control.y} ${flow.to.x} ${flow.to.y}`;
  const dx = flow.to.x - flow.control.x;
  const dy = flow.to.y - flow.control.y;
  const len = Math.hypot(dx, dy) || 1;
  const ux = dx / len;
  const uy = dy / len;
  const tip = { x: flow.to.x - ux * 6, y: flow.to.y - uy * 6 };
  const head = `M ${tip.x} ${tip.y} L ${tip.x - ux * 13 - uy * 7} ${tip.y - uy * 13 + ux * 7} L ${tip.x - ux * 13 + uy * 7} ${tip.y - uy * 13 - ux * 7} Z`;
  const headOpacity = clamp01((flow.progress - 0.85) / 0.15);
  const travel = 1.25; // seconds for one packet to cross
  return (
    <g opacity={flow.opacity}>
      <path d={d} fill="none" stroke="#ffffff" strokeWidth={7} strokeLinecap="round" opacity={0.85}
        pathLength={1} strokeDasharray="1 1" strokeDashoffset={1 - flow.progress} />
      <path d={d} fill="none" stroke={flow.color} strokeWidth={3} strokeLinecap="round"
        pathLength={1} strokeDasharray="1 1" strokeDashoffset={1 - flow.progress} />
      <circle cx={flow.from.x} cy={flow.from.y} r={4.5} fill={flow.color} stroke="#fff" strokeWidth={2} />
      <path d={head} fill={flow.color} stroke="#fff" strokeWidth={1.5} strokeLinejoin="round" opacity={headOpacity} />
      {flow.progress >= 1 &&
        Array.from({ length: flow.packets }, (_, i) => {
          const u = ((flow.age - 0.55) / travel + i / flow.packets) % 1;
          if (u < 0) return null;
          const p = quad(flow, u);
          const a = Math.sin(Math.PI * u);
          return (
            <circle key={i} cx={p.x} cy={p.y} r={6.5} fill={flow.color} stroke="#fff" strokeWidth={2.25}
              opacity={Math.min(1, a * 1.6)} />
          );
        })}
    </g>
  );
}

/** What a flow carries, pinned at its midpoint. */
export function FlowLabel({ flow }: { flow: FrameFlow }) {
  if (!flow.label) return null;
  const mid = quad(flow, 0.5);
  const o = flow.opacity * clamp01((flow.progress - 0.45) / 0.3);
  if (o <= 0.01) return null;
  return (
    <div
      className="im-flow-label"
      style={{ left: mid.x, top: mid.y, opacity: o, borderColor: flow.color, color: flow.color }}
    >
      {flow.label}
    </div>
  );
}

/** Pipeline stages across the top of the canvas; active ones light up. */
export function StageRail({ rail }: { rail: NonNullable<MotionFrame["rail"]> }) {
  return (
    <div className="im-rail" style={{ left: rail.x, top: rail.y, opacity: rail.opacity }}>
      {rail.steps.map((step: FrameRailStep, i) => (
        <React.Fragment key={step.id}>
          {i > 0 && <span className="im-rail-arrow">→</span>}
          <span
            className="im-rail-step"
            style={{
              background: `rgba(37, 99, 235, ${step.active.toFixed(3)})`,
              borderColor: step.active > 0.5 ? "#1d4ed8" : "#cbd5e1",
              color: step.active > 0.5 ? "#ffffff" : "#334155",
              transform: `scale(${1 + 0.07 * step.active})`,
              boxShadow: step.active > 0.01 ? `0 0 0 ${(4 * step.active).toFixed(2)}px rgba(37, 99, 235, 0.22)` : undefined,
            }}
          >
            {step.label}
          </span>
        </React.Fragment>
      ))}
    </div>
  );
}

// ---------------------------------------------------------------------------------------------
// Callout card
// ---------------------------------------------------------------------------------------------

/** Kicker + title + code sections; linked lines carry `data-im-line` so leaders can find them. */
export function Callout({ callout }: { callout: FrameCallout }) {
  const hasHead = Boolean(callout.kicker || callout.title);
  return (
    <div
      className={`im-callout ${hasHead ? "has-head" : ""}`}
      style={{
        left: callout.x,
        top: callout.y,
        width: callout.width,
        opacity: callout.opacity,
        transform: `translateX(${(1 - callout.opacity) * -14}px)`,
      }}
    >
      {hasHead && (
        <div
          className="im-callout-head"
          style={{ opacity: callout.headReveal, transform: `translateY(${(1 - callout.headReveal) * 6}px)` }}
        >
          {callout.kicker && <div className="im-callout-kicker">{callout.kicker}</div>}
          {callout.title && <div className="im-callout-title">{callout.title}</div>}
        </div>
      )}
      {callout.sections.map((sec, si) => (
        <div key={si} className={`im-sec im-sec-${sec.chrome}`}>
          {sec.chrome === "window" ? (
            <div className="im-window-bar">
              <span className="im-dot r" />
              <span className="im-dot y" />
              <span className="im-dot g" />
              {sec.file && <span className="im-window-file">{sec.file}</span>}
              <span className="im-window-tag" style={sec.accent ? { color: sec.accent, borderColor: sec.accent } : undefined}>
                {sec.label}
              </span>
            </div>
          ) : (
            <div className="im-sec-head" style={{ opacity: sec.reveal }}>
              <span className="im-sec-label" style={sec.accent ? { color: sec.accent } : undefined}>
                {sec.label}
              </span>
              {sec.file && <span className="im-sec-file">{sec.file}</span>}
            </div>
          )}
          <div className="im-sec-body">
            {sec.lines.map((line) => (
              <div
                key={line.key}
                data-im-line={line.key}
                className={`im-line ${line.linked ? "linked" : ""}`}
                style={{ opacity: line.reveal, transform: `translateX(${(1 - line.reveal) * 10}px)` }}
              >
                <code>{highlightRust(line.code)}</code>
              </div>
            ))}
          </div>
        </div>
      ))}
    </div>
  );
}

// ---------------------------------------------------------------------------------------------
// Pointer & title card
// ---------------------------------------------------------------------------------------------

export function Pointer({ pointer }: { pointer: NonNullable<MotionFrame["pointer"]> }) {
  return (
    <svg
      className="im-pointer"
      width="26"
      height="30"
      viewBox="0 0 26 30"
      style={{
        left: pointer.x - 3,
        top: pointer.y - 2,
        opacity: pointer.opacity,
        transform: `scale(${pointer.pressed ? 0.88 : 1})`,
      }}
    >
      <path
        d="M3 2 L3 24 L9 18.5 L13.2 27.5 L17 25.8 L12.9 17 L21 17 Z"
        fill="#0f172a"
        stroke="#ffffff"
        strokeWidth="2"
        strokeLinejoin="round"
      />
    </svg>
  );
}

export function TitleCard({ spec, age }: { spec: TitleCardSpec; age: number }) {
  const veil = easeOutCubic(clamp01(age / 0.7));
  const head = easeOutCubic(clamp01((age - 0.25) / 0.6));
  const sub = easeOutCubic(clamp01((age - 0.85) / 0.6));
  const stepGap = spec.style === "flow" ? 0.16 : 0.22;
  const foot = easeOutCubic(clamp01((age - 1.3 - spec.steps.length * stepGap - 0.2) / 0.6));
  return (
    <div className="im-title" style={{ opacity: veil }}>
      <div className="im-title-inner">
        <div className="im-title-kicker" style={{ opacity: head }}>
          {spec.kicker}
        </div>
        <h1 style={{ opacity: head, transform: `translateY(${(1 - head) * 16}px)` }}>{spec.headline}</h1>
        {spec.sub && (
          <p className="im-title-sub" style={{ opacity: sub, transform: `translateY(${(1 - sub) * 10}px)` }}>
            {spec.sub}
          </p>
        )}
        <div className={`im-title-steps ${spec.style}`}>
          {spec.steps.map((step, i) => {
            const p = easeOutCubic(clamp01((age - 1.25 - i * stepGap) / 0.45));
            return (
              <React.Fragment key={step.name}>
                {i > 0 && (
                  <span className="im-title-arrow" style={{ opacity: p }}>
                    →
                  </span>
                )}
                <span className="im-title-step" style={{ opacity: p, transform: `translateY(${(1 - p) * 8}px)` }}>
                  {spec.style === "steps" && <b>{String(i + 1).padStart(2, "0")}</b>}
                  <span className="im-title-step-name">{step.name}</span>
                  {step.verb && <span className="im-title-step-verb">{step.verb}</span>}
                </span>
              </React.Fragment>
            );
          })}
        </div>
        {spec.footer && (
          <div className="im-title-foot" style={{ opacity: foot }}>
            {spec.footer}
          </div>
        )}
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------------------------
// Chapter card
// ---------------------------------------------------------------------------------------------

/** "Step 3 of 7", "Steps 1–2 of 7", or "Steps 1, 4 of 7". */
export function chapterKicker(focus: number[], total: number) {
  const n = focus.map((i) => i + 1);
  if (n.length === 1) return `Step ${n[0]} of ${total}`;
  const contiguous = n.every((v, i) => i === 0 || v === n[i - 1] + 1);
  return `Steps ${contiguous ? `${n[0]}–${n[n.length - 1]}` : n.join(", ")} of ${total}`;
}

const CHAPTER_WIPE = 0.45;

/**
 * Interstitial between beats. Wipes in from below; the kicker and headline rise in, the chain of
 * steps follows (finished ones ticked), then the focused step pops forward. Over the last
 * `CHAPTER_WIPE` seconds it wipes out through the top, uncovering the stage.
 */
export function ChapterCard({ spec, age, left }: { spec: ChapterCardSpec; age: number; left: number }) {
  const focus = (Array.isArray(spec.focus) ? spec.focus : [spec.focus]).slice().sort((a, b) => a - b);
  const first = focus.length ? focus[0] : 0;
  const done = new Set(spec.done ?? spec.steps.map((_, i) => i).filter((i) => i < first));
  const headline = spec.headline ?? focus.map((i) => spec.steps[i]?.name ?? "").filter(Boolean).join(" + ");
  const kicker = spec.kicker ?? chapterKicker(focus, spec.steps.length);

  const enter = easeInOutCubic(clamp01(age / CHAPTER_WIPE));
  const exit = easeInOutCubic(1 - clamp01(left / CHAPTER_WIPE));
  const clip = `inset(${(1 - enter) * 100}% 0 ${exit * 100}% 0)`;
  const wiping = enter < 1 ? enter : exit > 0 ? 1 - exit : 1;
  const edgeTop = enter < 1 ? (1 - enter) * 100 : (1 - exit) * 100;
  const edgeOpacity = wiping < 1 ? clamp01(wiping * 8) * clamp01((1 - wiping) * 8) : 0;
  const drift = (1 - enter) * 56 - exit * 56;

  const kick = easeOutCubic(clamp01((age - 0.12) / 0.4));
  const sub = easeOutCubic(clamp01((age - 0.6) / 0.5));
  const chainAt = 0.4;
  const gap = 0.05;
  const pop = clamp01((age - (chainAt + spec.steps.length * gap + 0.05)) / 0.5);
  const popScale = 1 + 0.1 * easeOutBack(pop);
  const glow = easeOutCubic(pop);

  return (
    <div className={`im-chapter ${spec.layout ?? "full"} ${spec.tone ?? "dark"}`}>
      <div className="im-chapter-panel">
        <div className="im-chapter-fill" style={{ clipPath: clip, WebkitClipPath: clip }}>
          <div className="im-chapter-inner" style={{ transform: `translateY(${drift}px)` }}>
            <div className="im-chapter-kicker" style={{ opacity: kick, transform: `translateY(${(1 - kick) * 10}px)` }}>
              {kicker}
            </div>
            <h1>
              <RevealWords text={headline} age={age - 0.22} />
            </h1>
            {spec.sub && (
              <p className="im-chapter-sub" style={{ opacity: sub, transform: `translateY(${(1 - sub) * 10}px)` }}>
                {spec.sub}
              </p>
            )}
            <div className="im-chapter-chain">
              {spec.steps.map((step, i) => {
                const p = easeOutCubic(clamp01((age - chainAt - i * gap) / 0.35));
                const isFocus = focus.includes(i);
                const state = isFocus ? "focus" : done.has(i) ? "done" : "todo";
                const dim = state === "todo" ? 0.42 : state === "done" ? 0.78 : 1;
                const tick = easeOutBack(clamp01((age - chainAt - i * gap - 0.2) / 0.3));
                return (
                  <React.Fragment key={`${step.name}-${i}`}>
                    {i > 0 && (
                      <span className={`im-chapter-arrow${isFocus ? " lead" : ""}`} style={{ opacity: p * (isFocus ? 1 : dim) }}>
                        →
                      </span>
                    )}
                    <span
                      className={`im-chapter-step ${state}`}
                      style={{
                        opacity: p * dim,
                        transform: `translateY(${(1 - p) * 12}px) scale(${isFocus ? popScale : 1})`,
                        boxShadow: isFocus
                          ? `0 0 0 ${3 * glow}px rgba(96, 165, 250, ${0.4 * glow}), 0 0 ${40 * glow}px rgba(59, 130, 246, ${0.6 * glow})`
                          : undefined,
                      }}
                    >
                      {state === "done" && (
                        <span className="im-chapter-check" style={{ transform: `scale(${Math.max(0, tick)})` }}>
                          ✓
                        </span>
                      )}
                      <span className="im-chapter-step-name">{step.name}</span>
                      {step.verb && <span className="im-chapter-step-verb">{step.verb}</span>}
                    </span>
                  </React.Fragment>
                );
              })}
            </div>
          </div>
        </div>
        {edgeOpacity > 0.01 && <div className="im-chapter-edge" style={{ top: `${edgeTop}%`, opacity: edgeOpacity }} />}
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------------------------
// Everything together
// ---------------------------------------------------------------------------------------------

/** Full-viewport, click-through layer rendering every component for the current frame. */
export function IsoMotionOverlay({ store }: { store: MotionStore }) {
  const s = useSyncExternalStore(store.subscribe, store.get, store.get);
  return (
    <div className="im-layer" aria-hidden="true">
      {s.spotlight && s.spotlight.opacity > 0.005 && <Spotlight spotlight={s.spotlight} />}

      <svg className="im-svg" width="100%" height="100%">
        <defs>
          <filter id="im-glow" x="-50%" y="-50%" width="200%" height="200%">
            <feGaussianBlur stdDeviation="3" result="b" />
            <feMerge>
              <feMergeNode in="b" />
              <feMergeNode in="SourceGraphic" />
            </feMerge>
          </filter>
        </defs>
        {s.flows.map((f, i) => (
          <Flow key={`flow-${i}`} flow={f} />
        ))}
        {s.callouts.map((c) =>
          c.leaders.map((l, i) => <Leader key={`${c.id}-${i}`} leader={l} t={s.t} phase={i} opacity={c.opacity} />)
        )}
        {s.links.map((link, i) => (
          <Leader
            key={`link-${i}`}
            leader={link.leader}
            t={s.t}
            color={link.color}
            opacity={link.opacity}
            origin="ring"
          />
        ))}
        {s.focusRings.map((r, i) => (
          <FocusRing key={`ring-${i}`} rect={r.rect} opacity={r.opacity} t={s.t} />
        ))}
        {s.ripples.map((r, i) => (
          <Ripple key={`rip-${i}`} {...r} />
        ))}
      </svg>

      {s.flows.map((f, i) => (
        <FlowLabel key={`flow-label-${i}`} flow={f} />
      ))}
      {s.callouts.map((c) =>
        c.labels.map((l, i) =>
          l.opacity > 0.01 ? <PartLabel key={`${c.id}-label-${i}`} label={l} opacity={c.opacity} /> : null
        )
      )}
      {s.callouts.map((c) => (
        <Callout key={c.id} callout={c} />
      ))}
      {s.rail && <StageRail rail={s.rail} />}
      {s.caption && s.canvas && s.captionStyle === "headline" && <Headline canvas={s.canvas} caption={s.caption} />}
      {s.caption && s.subtitleAnchor && s.captionStyle === "subtitle" && (
        <Subtitle anchor={s.subtitleAnchor} caption={s.caption} />
      )}
      {s.pointer && <Pointer pointer={s.pointer} />}
      {s.chapter && <ChapterCard spec={s.chapter.spec} age={s.chapter.age} left={s.chapter.left} />}
      {s.titleCard && <TitleCard spec={s.titleCard.spec} age={s.titleCard.age} />}
    </div>
  );
}
