import React, { useEffect, useRef, useState } from "react";
import { desktopApi } from "../ipc";
import type { ChatArchiveSearchHitDto, DesktopSnapshot } from "../types";
import { SearchIcon, XIcon } from "./AnvilIcon";

interface SearchPaletteProps {
  open: boolean;
  snapshot: DesktopSnapshot;
  onClose: () => void;
  onSelectChat: (destination: string) => void;
  onSelectProject: (projectId: string) => void;
  onNewChat: () => void;
  onOpenConnections: () => void;
}

export const SearchPalette: React.FC<SearchPaletteProps> = ({
  open,
  snapshot,
  onClose,
  onSelectChat,
  onSelectProject,
  onNewChat,
  onOpenConnections,
}) => {
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<ChatArchiveSearchHitDto[]>([]);
  const [searching, setSearching] = useState(false);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (open) {
      setQuery("");
      setHits([]);
      window.setTimeout(() => inputRef.current?.focus(), 20);
    }
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const trimmed = query.trim();
    if (trimmed.length < 2) {
      setHits([]);
      return;
    }
    const handle = window.setTimeout(() => {
      setSearching(true);
      void desktopApi
        .searchChatArchive(trimmed)
        .then((res) => setHits(res))
        .catch(() => setHits([]))
        .finally(() => setSearching(false));
    }, 180);
    return () => window.clearTimeout(handle);
  }, [query, open]);

  if (!open) return null;

  const qLower = query.trim().toLowerCase();
  const matchingChats = snapshot.chats.filter(
    (c) =>
      !qLower ||
      (c.title ?? "").toLowerCase().includes(qLower) ||
      (c.last_preview ?? "").toLowerCase().includes(qLower)
  );
  const matchingProjects = snapshot.projects.filter(
    (p) =>
      !qLower ||
      (p.name ?? "").toLowerCase().includes(qLower) ||
      (p.project_id ?? "").toLowerCase().includes(qLower) ||
      (p.summary ?? "").toLowerCase().includes(qLower)
  );

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="palette-card"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-label="Quick Switch and Archive Search"
      >
        <div className="palette-input-row">
          <SearchIcon size={15} className="palette-icon" />
          <input
            ref={inputRef}
            className="palette-input"
            placeholder="Search chat archive, jump to a chat or project…"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") onClose();
            }}
          />
          <button type="button" className="icon-btn" onClick={onClose} aria-label="Close search">
            <XIcon size={15} />
          </button>
        </div>

        <div className="palette-body">
          {!qLower && (
            <div className="palette-group">
              <div className="palette-group-title">Quick Actions</div>
              <button
                type="button"
                className="palette-row"
                onClick={() => {
                  onNewChat();
                  onClose();
                }}
              >
                <span>New Chat</span>
                <span className="kbd-hint">Ctrl+N</span>
              </button>
              <button
                type="button"
                className="palette-row"
                onClick={() => {
                  onOpenConnections();
                  onClose();
                }}
              >
                <span>Switch Daemon Connection / Pair Device</span>
                <span className="kbd-hint">Ctrl+,</span>
              </button>
            </div>
          )}

          {matchingChats.length > 0 && (
            <div className="palette-group">
              <div className="palette-group-title">Chats</div>
              {matchingChats.slice(0, 6).map((c) => (
                <button
                  key={c.destination}
                  type="button"
                  className="palette-row"
                  onClick={() => {
                    onSelectChat(c.destination);
                    onClose();
                  }}
                >
                  <div className="palette-row-main">
                    <span className="palette-row-title">{c.title}</span>
                    {c.last_preview && (
                      <span className="palette-row-sub">{c.last_preview}</span>
                    )}
                  </div>
                  <span className="mono-chip">{c.message_count}</span>
                </button>
              ))}
            </div>
          )}

          {matchingProjects.length > 0 && (
            <div className="palette-group">
              <div className="palette-group-title">Projects</div>
              {matchingProjects.slice(0, 5).map((p) => (
                <button
                  key={p.project_id}
                  type="button"
                  className="palette-row"
                  onClick={() => {
                    onSelectProject(p.project_id);
                    onClose();
                  }}
                >
                  <div className="palette-row-main">
                    <span className="palette-row-title">{p.name}</span>
                    <span className="palette-row-sub">{p.summary || p.project_id}</span>
                  </div>
                  <span className="mono-chip">{p.preferred_harness}</span>
                </button>
              ))}
            </div>
          )}

          {query.trim().length >= 2 && (
            <div className="palette-group">
              <div className="palette-group-title">
                Archive Matches {searching ? "· searching…" : `(${hits.length})`}
              </div>
              {hits.length === 0 && !searching ? (
                <div className="palette-empty">No archived messages matched “{query.trim()}”.</div>
              ) : (
                hits.map((h) => (
                  <button
                    key={`${h.destination}-${h.message_id}`}
                    type="button"
                    className="palette-row"
                    onClick={() => {
                      onSelectChat(h.destination);
                      onClose();
                    }}
                  >
                    <div className="palette-row-main">
                      <span className="palette-row-title">
                        {h.sender} · {h.destination}
                      </span>
                      <span className="palette-row-sub">{h.snippet || h.content}</span>
                    </div>
                  </button>
                ))
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
