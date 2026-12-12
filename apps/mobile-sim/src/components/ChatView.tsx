import React, { useEffect, useRef, useState } from "react";
import type { MobileChatSnapshot } from "../types";
import { QueueReceiptCard } from "./QueueReceiptCard";

interface ChatViewProps {
  snapshot: MobileChatSnapshot;
  onDraftChange: (text: string) => void;
  onSend: (text: string) => void;
  onRetry: (localId: string) => void;
  onReplyPending: (messageId: string, choice: string) => void;
  onSelectWorker: (label: string | null) => void;
  onLoadOlder: () => void;
  onRefresh: () => void;
  onUnpair: () => void;
}

function renderInlineMarkdown(text: string): React.ReactNode[] {
  const parts = text.split(/(`[^`]+`|\*\*[^*]+\*\*)/g);
  return parts.map((part, i) => {
    if (part.startsWith("`") && part.endsWith("`")) {
      return (
        <code key={i} className="ios-inline-code">
          {part.slice(1, -1)}
        </code>
      );
    }
    if (part.startsWith("**") && part.endsWith("**")) {
      return <strong key={i}>{part.slice(2, -2)}</strong>;
    }
    return <React.Fragment key={i}>{part}</React.Fragment>;
  });
}

/** 1:1 visual equivalent of `ChatView.swift`. */
export const ChatView: React.FC<ChatViewProps> = ({
  snapshot,
  onDraftChange,
  onSend,
  onRetry,
  onReplyPending,
  onSelectWorker,
  onLoadOlder,
  onRefresh,
  onUnpair,
}) => {
  const draft = snapshot.draft_text ?? "";
  const [showInfo, setShowInfo] = useState(false);
  const bottomRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    bottomRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [snapshot.messages.length]);

  const cluster = snapshot.cluster;
  const phasePrefix =
    snapshot.connection_phase === "connected"
      ? ""
      : snapshot.connection_phase === "connecting"
      ? "Connecting · "
      : snapshot.connection_phase === "reconnecting"
      ? "Reconnecting · "
      : snapshot.connection_phase === "auth_failed"
      ? "Auth Failed · "
      : "Offline · ";

  const subtitle = !cluster
    ? phasePrefix ? phasePrefix.slice(0, -3) : "Connected"
    : cluster.role === "follower" && cluster.leader_label
    ? `${phasePrefix}${cluster.node_label} (follower) → ${cluster.leader_label}`
    : `${phasePrefix}${cluster.node_label} (${cluster.role})`;

  const dotClass =
    snapshot.connection_phase === "connected"
      ? "ok"
      : snapshot.connection_phase === "connecting" || snapshot.connection_phase === "reconnecting"
      ? "warn"
      : "err";

  const activityText =
    snapshot.activity.kind === "idle" || snapshot.activity.kind === "failed"
      ? null
      : snapshot.activity.kind === "buffering"
      ? `Buffering burst (${snapshot.activity.count})…`
      : snapshot.activity.kind === "thinking"
      ? snapshot.activity.summary
        ? `Thinking: ${snapshot.activity.summary}`
        : "Thinking…"
      : "Composing reply…";

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    if (!draft.trim()) return;
    onSend(draft);
    onDraftChange("");
  };

  return (
    <div className="ios-chat-root">
      <div className="ios-navbar">
        <div style={{ width: 32 }} />
        <div className="ios-nav-title-wrap">
          <div className="ios-nav-title-row">
            <span className={`ios-status-dot ${dotClass}`} />
            <span className="ios-nav-title">Anvil Agents</span>
          </div>
          <div className="ios-nav-subtitle">
            {subtitle}
            {snapshot.active_profile_name ? ` · ${snapshot.active_profile_name}` : ""}
          </div>
        </div>
        <button
          type="button"
          className="ios-nav-info-btn"
          onClick={() => {
            onRefresh();
            setShowInfo(true);
          }}
          aria-label="Daemon info"
        >
          ⓘ
        </button>
      </div>

      {snapshot.pending_replies.length > 0 && (
        <div className="ios-pending-strip">
          {snapshot.pending_replies.map((item) => (
            <div key={item.message_id} className="ios-pending-card">
              <div className="ios-pending-head">
                {item.project_id ? `[${item.project_id}] ` : ""}
                {item.title || item.kind}
              </div>
              <div className="ios-pending-q">{item.question || item.content}</div>
              {item.choices.length > 0 && (
                <div className="ios-choice-row">
                  {item.choices.map((choice) => (
                    <button
                      key={choice}
                      type="button"
                      className="ios-choice-pill"
                      onClick={() => onReplyPending(item.message_id, choice)}
                    >
                      {choice}
                    </button>
                  ))}
                </div>
              )}
            </div>
          ))}
        </div>
      )}

      {snapshot.sync_progress?.is_syncing && (
        <div className="ios-activity-pill">
          <span className="ios-spinner" />
          <span>
            Syncing events ({snapshot.sync_progress.replayed_count}/
            {snapshot.sync_progress.total_to_replay || "?"})…
          </span>
        </div>
      )}

      {snapshot.connection_phase === "auth_failed" && (
        <div className="ios-auth-banner">
          <span>{snapshot.last_error || "Device token revoked."}</span>
          <button type="button" onClick={onUnpair}>
            Re-pair
          </button>
        </div>
      )}

      <div className="ios-timeline">
        {snapshot.has_more_history && (
          <button
            type="button"
            className="ios-load-older"
            disabled={snapshot.is_loading_history}
            onClick={onLoadOlder}
          >
            {snapshot.is_loading_history ? "Loading…" : "Load earlier messages"}
          </button>
        )}

        {snapshot.messages.length === 0 ? (
          <div className="ios-empty">
            <div className="ios-empty-title">
              {snapshot.connection_phase === "connected" ? "Connected to Anvil" : "Connecting…"}
            </div>
            <div className="ios-empty-sub">
              Send a message below to talk with your elected leader daemon.
            </div>
          </div>
        ) : (
          snapshot.messages.map((msg) => {
            const isUser = msg.sender_kind === "user";
            const timeStr = new Date(msg.created_at_epoch_ms).toLocaleTimeString([], {
              hour: "numeric",
              minute: "2-digit",
            });
            return (
              <div key={msg.id} className={`ios-msg-row ${isUser ? "user" : "assistant"}`}>
                <div className={`ios-bubble ${isUser ? "user" : "assistant"}`}>
                  <div className="ios-bubble-text">
                    {isUser
                      ? msg.content
                      : msg.content.split("\n").map((line, idx) => (
                          <div key={idx}>{renderInlineMarkdown(line)}</div>
                        ))}
                  </div>
                  {msg.receipts.map((rcpt) => (
                    <QueueReceiptCard key={rcpt.receipt_key} receipt={rcpt} />
                  ))}
                </div>
                <div className="ios-msg-meta">
                  {msg.delivery_state.kind === "sending" ? (
                    <span>Sending…</span>
                  ) : msg.delivery_state.kind === "failed" ? (
                    <>
                      <span className="err-text">Failed: {msg.delivery_state.reason}</span>
                      <button
                        type="button"
                        className="ios-retry-btn"
                        onClick={() => onRetry(msg.id)}
                      >
                        Retry
                      </button>
                    </>
                  ) : msg.processing_error ? (
                    <div style={{ display: "flex", flexDirection: "column", gap: 4, alignItems: isUser ? "flex-end" : "flex-start" }}>
                      <span className="err-text">
                        Processing failed{msg.failed_stage ? ` (${msg.failed_stage})` : ""}:{" "}
                        {msg.processing_error}
                      </span>
                      {msg.actionable_hint && (
                        <span style={{ fontSize: 11, opacity: 0.85 }}>{msg.actionable_hint}</span>
                      )}
                      {msg.retryable !== false && (
                        <button
                          type="button"
                          className="ios-retry-btn"
                          onClick={() => onRetry(msg.id)}
                        >
                          Retry (no duplicate)
                        </button>
                      )}
                    </div>
                  ) : (
                    <span>
                      {timeStr}
                      {!isUser && msg.project_id ? ` · ${msg.project_id}` : ""}
                      {msg.requires_reply ? " · awaiting reply" : ""}
                    </span>
                  )}
                </div>
              </div>
            );
          })
        )}
        <div ref={bottomRef} />
      </div>

      {activityText && (
        <div className="ios-activity-pill">
          <span className="ios-spinner" />
          <span>{activityText}</span>
        </div>
      )}

      {snapshot.available_workers.length > 0 && (
        <div className="ios-worker-bar">
          <span className="ios-worker-bar-label">Node:</span>
          <button
            type="button"
            className={`ios-worker-chip ${snapshot.selected_worker === null ? "active" : ""}`}
            onClick={() => onSelectWorker(null)}
            title="Automatic capability-aware routing (e.g. iOS builds route to Mac)"
          >
            Auto
          </button>
          {snapshot.available_workers.map((w) => (
            <button
              key={w.node_id}
              type="button"
              className={`ios-worker-chip ${snapshot.selected_worker === w.label ? "active" : ""}`}
              onClick={() => onSelectWorker(w.label)}
              title={`${w.label} (${w.role} · ${w.os || "unknown"}${w.capabilities.length ? ` · ${w.capabilities.join(", ")}` : ""})`}
            >
              <span className={`ios-worker-dot ${w.online ? "online" : ""}`} />
              <span>
                {w.label}
                {w.platform_badge ? ` · ${w.platform_badge}` : w.role === "leader" ? " (leader)" : ""}
              </span>
            </button>
          ))}
        </div>
      )}

      <form className="ios-composer" onSubmit={handleSubmit}>
        <input
          className="ios-composer-input"
          value={draft}
          onChange={(e) => onDraftChange(e.target.value)}
          placeholder="Message Anvil…"
        />
        <button
          type="submit"
          className={`ios-send-btn ${draft.trim() ? "ready" : ""}`}
          disabled={!draft.trim()}
          aria-label="Send"
        >
          ↑
        </button>
      </form>

      {showInfo && (
        <div className="ios-sheet-backdrop" onClick={() => setShowInfo(false)}>
          <div className="ios-sheet" onClick={(e) => e.stopPropagation()}>
            <div className="ios-sheet-header">
              <strong>Daemon Info</strong>
              <button type="button" className="ios-done-btn" onClick={() => setShowInfo(false)}>
                Done
              </button>
            </div>
            <div className="ios-sheet-kv">
              <span>Target Daemon</span>
              <span>{snapshot.server_url || "-"}</span>
            </div>
            <div className="ios-sheet-kv">
              <span>Connected Node</span>
              <span>{cluster ? `${cluster.node_label} (${cluster.role})` : "-"}</span>
            </div>
            <div className="ios-sheet-kv">
              <span>Elected Leader</span>
              <span>
                {cluster
                  ? cluster.role === "leader"
                    ? `${cluster.node_label} (this node)`
                    : cluster.leader_label || cluster.leader_addr || "-"
                  : "-"}
              </span>
            </div>
            <div className="ios-sheet-kv">
              <span>Term / Cursor</span>
              <span>{cluster ? `t${cluster.term}:s${cluster.head_seq}` : "-"}</span>
            </div>
            <div className="ios-sheet-kv">
              <span>LLM</span>
              <span>{cluster ? `${cluster.llm_provider} / ${cluster.llm_model}` : "-"}</span>
            </div>
            <button
              type="button"
              className="ios-danger-btn"
              onClick={() => {
                setShowInfo(false);
                onUnpair();
              }}
            >
              Disconnect &amp; Unpair
            </button>
          </div>
        </div>
      )}
    </div>
  );
};
