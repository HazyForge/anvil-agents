import React, { useEffect, useRef, useState } from "react";
import { desktopApi } from "../ipc";
import type { ChatAsideAnchorDto, ChatAsideThreadDto } from "../types";
import { ChatMarkdown } from "./ChatMarkdown";

interface ChatAsidePanelProps {
  open: boolean;
  destination: string;
  anchor: ChatAsideAnchorDto | null;
  threads: ChatAsideThreadDto[];
  activeThreadId: string | null;
  onSelectThread: (threadId: string | null) => void;
  onUpdateAnchor: (anchor: ChatAsideAnchorDto | null) => void;
  onThreadsChanged: (next: ChatAsideThreadDto[], activeId?: string | null) => void;
  onDraftToMainChat: (text: string) => void;
  onClose: () => void;
}

function starterChipsForAnchor(anchor: ChatAsideAnchorDto | null): string[] {
  if (!anchor || anchor.kind === "chat") {
    return [
      "What's running right now and are there any blockers?",
      "Check live quotas & model assignments across projects",
      "Explain any open inbox items or conflicts",
    ];
  }
  if (anchor.kind === "conflict") {
    return [
      "Inspect the conflicting files & git status — what changed?",
      "Which option is safer: Backup & Apply Source or Keep Destination?",
      "Check the sync conflict code to see what each button actually does",
    ];
  }
  if (anchor.kind === "question") {
    return [
      "What is this actually asking and why?",
      "Check the live quotas & code — is this recommendation right?",
      "How would a temporary override vs unlock with xhigh floor work?",
    ];
  }
  return [
    "Explain what's happening here from live state & code",
    "Check the relevant project files and git status",
    "What's the cleanest next move to reply in main chat?",
  ];
}

function formatThreadLabel(t: ChatAsideThreadDto): string {
  const title = t.anchor?.title?.trim() || t.anchor?.project_id?.trim() || "General Chat Aside";
  const count = t.turns?.length ?? 0;
  return `${title.slice(0, 42)}${title.length > 42 ? "…" : ""} (${count})`;
}

export const ChatAsidePanel: React.FC<ChatAsidePanelProps> = ({
  open,
  destination,
  anchor,
  threads,
  activeThreadId,
  onSelectThread,
  onUpdateAnchor,
  onThreadsChanged,
  onDraftToMainChat,
  onClose,
}) => {
  const [input, setInput] = useState("");
  const [pendingUserText, setPendingUserText] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLTextAreaElement | null>(null);

  const activeThread = threads.find((t) => t.thread_id === activeThreadId) ?? null;
  const effectiveAnchor = activeThread?.anchor ?? anchor;

  useEffect(() => {
    if (open) {
      inputRef.current?.focus();
    }
  }, [open, activeThreadId, anchor?.message_id, anchor?.prompt_id, anchor?.entry_id]);

  useEffect(() => {
    if (bodyRef.current) {
      bodyRef.current.scrollTop = bodyRef.current.scrollHeight;
    }
  }, [activeThread?.turns.length, busy, open]);

  if (!open) return null;

  const handleSend = async (rawText?: string) => {
    const text = (rawText ?? input).trim();
    if (!text || busy) return;
    setBusy(true);
    setPendingUserText(text);
    setError(null);
    if (!rawText) setInput("");
    try {
      const updated = await desktopApi.sendChatAside({
        destination,
        threadId: activeThread?.thread_id ?? null,
        anchor: effectiveAnchor ?? { kind: "chat" },
        message: text,
      });
      const merged = [
        updated,
        ...threads.filter((t) => t.thread_id !== updated.thread_id),
      ];
      onThreadsChanged(merged, updated.thread_id);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      if (!rawText) setInput(text);
    } finally {
      setBusy(false);
      setPendingUserText(null);
    }
  };

  const handleClear = async () => {
    if (!activeThread || busy) return;
    setBusy(true);
    setError(null);
    try {
      await desktopApi.clearChatAside(activeThread.thread_id);
      const remaining = threads.filter((t) => t.thread_id !== activeThread.thread_id);
      onThreadsChanged(remaining, remaining[0]?.thread_id ?? null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const starters = starterChipsForAnchor(effectiveAnchor);

  return (
    <aside className="chat-aside-dock" aria-label="Chat Aside Advisor">
      <div className="aside-head">
        <div className="aside-head-title">
          <span className="aside-dot" aria-hidden="true" />
          <div>
            <div className="aside-title-row">
              <strong>Aside Advisor</strong>
              <span className="aside-ro-pill">Read-Only · Live + Code</span>
            </div>
            <div className="aside-subtitle">
              Discuss right here without triggering main chat or changing state
            </div>
          </div>
        </div>
        <div className="aside-head-actions">
          <button
            type="button"
            className="btn-ghost-xs"
            disabled={busy}
            title="Start a fresh aside thread"
            onClick={() => {
              onSelectThread(null);
              onUpdateAnchor({ kind: "chat" });
              setError(null);
            }}
          >
            + New
          </button>
          {activeThread && (
            <button
              type="button"
              className="btn-ghost-xs"
              disabled={busy}
              title="Clear this aside thread"
              onClick={() => void handleClear()}
            >
              Clear
            </button>
          )}
          <button
            type="button"
            className="btn-ghost-xs"
            onClick={onClose}
            title="Close Aside (Ctrl+/)"
            aria-label="Close Aside"
          >
            ×
          </button>
        </div>
      </div>

      {threads.length > 0 && (
        <div className="aside-thread-bar">
          <select
            className="aside-thread-select"
            value={activeThread?.thread_id ?? ""}
            onChange={(e) => {
              const id = e.target.value || null;
              onSelectThread(id);
              const found = threads.find((t) => t.thread_id === id);
              if (found) onUpdateAnchor(found.anchor);
            }}
            aria-label="Switch saved Aside thread"
          >
            <option value="">
              {anchor && anchor.kind !== "chat"
                ? `New Aside · ${anchor.title || anchor.project_id || anchor.kind}`
                : "New General Chat Aside"}
            </option>
            {threads.map((t) => (
              <option key={t.thread_id} value={t.thread_id}>
                {formatThreadLabel(t)}
              </option>
            ))}
          </select>
        </div>
      )}

      {effectiveAnchor && effectiveAnchor.kind !== "chat" && (
        <div className="aside-anchor-card">
          <div className="aside-anchor-head">
            <span className="aside-anchor-kind">{effectiveAnchor.kind.replace("_", " ")}</span>
            {effectiveAnchor.project_id && (
              <span className="mono-chip">{effectiveAnchor.project_id}</span>
            )}
            {effectiveAnchor.title && (
              <span className="aside-anchor-title">{effectiveAnchor.title}</span>
            )}
            {!activeThread && (
              <button
                type="button"
                className="btn-ghost-xs"
                style={{ marginLeft: "auto" }}
                onClick={() => onUpdateAnchor({ kind: "chat" })}
              >
                Unpin
              </button>
            )}
          </div>
          {effectiveAnchor.excerpt && (
            <div className="aside-anchor-excerpt">{effectiveAnchor.excerpt}</div>
          )}
        </div>
      )}

      <div ref={bodyRef} className="aside-body">
        {(!activeThread || activeThread.turns.length === 0) && !busy ? (
          <div className="aside-empty">
            <p className="aside-empty-copy">
              Ask me anything about this chat, a card, a quota call, a sync conflict, or how
              Anvil&apos;s own code works. I can inspect live state, quotas, KB docs, git diffs, and
              source files directly.
            </p>
            <div className="aside-starters">
              {starters.map((s) => (
                <button
                  key={s}
                  type="button"
                  className="aside-starter-chip"
                  disabled={busy}
                  onClick={() => void handleSend(s)}
                >
                  {s}
                </button>
              ))}
            </div>
          </div>
        ) : (
          <div className="aside-turns">
            {(activeThread?.turns ?? []).map((turn) => (
              <div key={turn.turn_id} className={`aside-turn role-${turn.role}`}>
                <div className="aside-turn-head">
                  <span className="aside-turn-author">
                    {turn.role === "user" ? "You" : "Aside Advisor"}
                  </span>
                  {turn.model && <span className="aside-turn-meta">{turn.model}</span>}
                  {turn.duration_ms != null && turn.duration_ms > 0 && (
                    <span className="aside-turn-meta">
                      {(turn.duration_ms / 1000).toFixed(1)}s
                    </span>
                  )}
                </div>
                <div className="aside-turn-content">
                  {turn.role === "assistant" ? (
                    <ChatMarkdown content={turn.content} />
                  ) : (
                    turn.content
                  )}
                </div>
                {turn.role === "assistant" && (
                  <div className="aside-turn-foot">
                    {(turn.inspected_sources ?? []).length > 0 && (
                      <div className="aside-sources">
                        <span className="aside-sources-label">Checked:</span>
                        {(turn.inspected_sources ?? []).slice(0, 6).map((src, i) => (
                          <span key={`${src}-${i}`} className="aside-source-pill">
                            {src}
                          </span>
                        ))}
                      </div>
                    )}
                    <button
                      type="button"
                      className="btn-ghost-xs aside-copy-btn"
                      onClick={() => onDraftToMainChat(turn.content)}
                      title="Copy into the main chat input (does not auto-send)"
                    >
                      Use in Main Chat
                    </button>
                  </div>
                )}
              </div>
            ))}
            {busy && pendingUserText && (
              <div className="aside-turn role-user">
                <div className="aside-turn-head">
                  <span className="aside-turn-author">You</span>
                </div>
                <div className="aside-turn-content">{pendingUserText}</div>
              </div>
            )}
            {busy && (
              <div className="aside-turn role-assistant thinking">
                <span className="aside-turn-author">Aside Advisor</span>
                <div className="aside-thinking-line">
                  Inspecting live cluster state &amp; codebase…
                </div>
              </div>
            )}
          </div>
        )}
      </div>

      {error && <div className="aside-error">{error}</div>}

      <div className="aside-composer">
        <textarea
          ref={inputRef}
          className="aside-textarea"
          rows={2}
          placeholder="Ask your Aside Advisor anything… (Enter to ask · Shift+Enter newline)"
          value={input}
          disabled={busy}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              void handleSend();
            }
          }}
        />
        <button
          type="button"
          className="btn-primary-sm aside-send-btn"
          disabled={busy || !input.trim()}
          onClick={() => void handleSend()}
        >
          {busy ? "Checking…" : "Ask"}
        </button>
      </div>
    </aside>
  );
};
