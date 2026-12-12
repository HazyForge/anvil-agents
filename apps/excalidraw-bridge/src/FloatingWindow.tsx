import React, { useRef } from "react";
import type { FloatingPanelRect } from "./layoutPrefs";

interface FloatingWindowProps {
  title: string;
  subtitle?: string;
  rect: FloatingPanelRect;
  zIndex?: number;
  onChangeRect: (next: FloatingPanelRect) => void;
  onDock: () => void;
  onClose: () => void;
  onFocus?: () => void;
  children: React.ReactNode;
}

/**
 * Draggable & resizable detachable floating window for Studio panels (ANV-17).
 */
export const FloatingWindow: React.FC<FloatingWindowProps> = ({
  title,
  subtitle,
  rect,
  zIndex = 38,
  onChangeRect,
  onDock,
  onClose,
  onFocus,
  children,
}) => {
  const dragRef = useRef<{
    mode: "move" | "resize";
    startX: number;
    startY: number;
    origin: FloatingPanelRect;
  } | null>(null);

  if (!rect.open) return null;

  const startPointer = (mode: "move" | "resize", e: React.PointerEvent) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    onFocus?.();
    dragRef.current = {
      mode,
      startX: e.clientX,
      startY: e.clientY,
      origin: { ...rect },
    };
    const handleMove = (ev: PointerEvent) => {
      const d = dragRef.current;
      if (!d) return;
      const dx = ev.clientX - d.startX;
      const dy = ev.clientY - d.startY;
      if (d.mode === "move") {
        const x = Math.max(8, Math.min(window.innerWidth - 160, d.origin.x + dx));
        const y = Math.max(48, Math.min(window.innerHeight - 90, d.origin.y + dy));
        onChangeRect({ ...d.origin, x, y });
      } else {
        const w = Math.max(320, Math.min(window.innerWidth - d.origin.x - 12, d.origin.w + dx));
        const h = Math.max(260, Math.min(window.innerHeight - d.origin.y - 12, d.origin.h + dy));
        onChangeRect({ ...d.origin, w, h });
      }
    };
    const handleUp = () => {
      dragRef.current = null;
      window.removeEventListener("pointermove", handleMove);
      window.removeEventListener("pointerup", handleUp);
    };
    window.addEventListener("pointermove", handleMove);
    window.addEventListener("pointerup", handleUp);
  };

  return (
    <section
      className="floating-window"
      style={{
        left: rect.x,
        top: rect.y,
        width: rect.w,
        height: rect.h,
        zIndex,
      }}
      onPointerDown={() => onFocus?.()}
    >
      <header
        className="floating-window-header"
        onPointerDown={(e) => startPointer("move", e)}
      >
        <div className="floating-window-title-group">
          <strong className="floating-window-title">{title}</strong>
          {subtitle && <span className="floating-window-subtitle">{subtitle}</span>}
        </div>
        <div
          className="floating-window-actions"
          onPointerDown={(e) => e.stopPropagation()}
        >
          <button
            type="button"
            className="btn-ghost-xs"
            title="Dock back into Studio side panel"
            onClick={onDock}
          >
            Dock
          </button>
          <button
            type="button"
            className="btn-ghost-xs"
            title="Close detached panel"
            onClick={onClose}
          >
            ✕
          </button>
        </div>
      </header>
      <div className="floating-window-body">{children}</div>
      <div
        className="floating-window-resize-handle"
        title="Drag to resize panel"
        onPointerDown={(e) => startPointer("resize", e)}
      />
    </section>
  );
};
