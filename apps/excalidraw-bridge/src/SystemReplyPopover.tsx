import React, { useLayoutEffect, useRef, useState } from "react";
import { ChatMarkdown } from "./ChatMarkdown";
import { computeReplyPopoverBounds, type ReplyPopoverBounds } from "./replyPopoverLayout";
import type { ChatMessageItem } from "./types";

interface SystemReplyPopoverProps {
  reply: ChatMessageItem;
  laneLabel: string;
  draft: string;
  onDraftChange: (text: string) => void;
  onSubmit: (e: React.FormEvent) => void;
  onOpenChat: () => void;
  onDismiss: () => void;
}

/**
 * Assistant reply over the Factory canvas while Chat is not visible. Long replies scroll inside
 * the popover, which stays under the header and above the Mats controls however tall either gets.
 */
export const SystemReplyPopover: React.FC<SystemReplyPopoverProps> = ({
  reply,
  laneLabel,
  draft,
  onDraftChange,
  onSubmit,
  onOpenChat,
  onDismiss,
}) => {
  const rootRef = useRef<HTMLDivElement | null>(null);
  const textRef = useRef<HTMLDivElement | null>(null);
  const [bounds, setBounds] = useState<ReplyPopoverBounds | null>(null);

  useLayoutEffect(() => {
    const pane = rootRef.current?.offsetParent;
    if (!(pane instanceof HTMLElement)) return;
    const footer = pane.querySelector(".viewport-footer-controls");
    const timeline = pane.querySelector(".timeline-dock");
    const hud = document.querySelector(".live-iso-hud");

    const measure = () => {
      const footerEl = pane.querySelector(".viewport-footer-controls");
      const timelineEl = pane.querySelector(".timeline-dock");
      const hudEl = document.querySelector(".live-iso-hud");
      const paneRect = pane.getBoundingClientRect();
      const next = computeReplyPopoverBounds({
        paneTop: paneRect.top,
        paneBottom: paneRect.bottom,
        overlayTopBottom: hudEl?.getBoundingClientRect().bottom ?? null,
        controlsTop: (footerEl ?? timelineEl)?.getBoundingClientRect().top ?? null,
      });
      setBounds((prev) =>
        prev && prev.bottom === next.bottom && prev.maxHeight === next.maxHeight ? prev : next
      );
    };

    measure();
    const observer = new ResizeObserver(measure);
    for (const el of [pane, footer, timeline, hud]) if (el) observer.observe(el);
    window.addEventListener("resize", measure);
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, []);

  // A newer reply reuses this popover (keeping a half-typed answer) but starts from its top.
  useLayoutEffect(() => {
    if (textRef.current) textRef.current.scrollTop = 0;
  }, [reply.id]);

  return (
    <div
      ref={rootRef}
      role="region"
      aria-label="Latest Anvil reply"
      className={`system-reply-toast ${
        reply.lane === "unsure" || reply.requires_reply ? "clarify" : ""
      }`}
      style={bounds ? { bottom: bounds.bottom, maxHeight: bounds.maxHeight } : undefined}
    >
      <div className="route-dock-head">
        <div className="route-dock-title">
          <span className={`chat-lane-tag ${reply.lane ?? ""}`}>{laneLabel}</span>
          {reply.item_kinds?.map((kind) => (
            <span key={kind} className={`chat-kind-tag ${kind}`}>
              {kind === "progress_report" ? "PROGRESS" : kind.toUpperCase()}
            </span>
          ))}
          <span>System Output</span>
        </div>
        <div className="row system-reply-actions" style={{ gap: 4 }}>
          <button type="button" className="mini-btn" onClick={onOpenChat}>
            Open Chat
          </button>
          <button
            type="button"
            className="pin-close"
            onClick={onDismiss}
            title="Dismiss"
            aria-label="Dismiss reply"
          >
            ×
          </button>
        </div>
      </div>
      <div ref={textRef} className="system-reply-text" tabIndex={0}>
        <ChatMarkdown content={reply.content} />
      </div>
      <form className="row" onSubmit={onSubmit}>
        <input
          type="text"
          placeholder="Reply right here & hit Enter..."
          value={draft}
          onChange={(e) => onDraftChange(e.target.value)}
        />
        <button className="btn primary" type="submit">
          Reply
        </button>
      </form>
    </div>
  );
};
