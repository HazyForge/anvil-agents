import React, { useCallback, useEffect, useRef, useState } from "react";
import { bridgeApi } from "./client";
import type {
  BrowserHandoffFrameDto,
  BrowserHandoffInput,
  BrowserHandoffSessionDto,
} from "./types";

export function upsertBrowserHandoff(
  prev: BrowserHandoffSessionDto[],
  session: BrowserHandoffSessionDto
): BrowserHandoffSessionDto[] {
  const idx = prev.findIndex((s) => s.session_id === session.session_id);
  const next =
    idx >= 0
      ? [...prev.slice(0, idx), session, ...prev.slice(idx + 1)]
      : [session, ...prev];
  return next
    .sort((a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at))
    .slice(0, 32);
}

export function harnessLoginTargetForQuota(
  provider: string
): { harness: string; provider?: string } | null {
  const lower = provider.trim().toLowerCase();
  if (lower === "openai-codex") return { harness: "codex" };
  if (lower === "anthropic-claude") return { harness: "claude" };
  if (lower === "google-ai-ultra-external") {
    return { harness: "pi", provider: "google-ai-ultra" };
  }
  if (lower === "google-ai-ultra" || lower.startsWith("antigravity-")) {
    return { harness: "agy" };
  }
  if (lower === "google-gemini-api") return { harness: "gemini" };
  return null;
}

export function isQuotaAuthError(sub: {
  status: string;
  error?: string | null;
  pool_note?: string | null;
}): boolean {
  if (sub.status === "unconfigured") return true;
  if (sub.status !== "error") return false;
  return /auth|login|sign.?in|401|403|oauth|expired|token/i.test(
    `${sub.error ?? ""} ${sub.pool_note ?? ""}`
  );
}

/** Compact inline alert banner shown in Studio Chat whenever a machine awaits human browser handoff. */
export function BrowserHandoffChatBanner({
  sessions,
  onOpenSession,
  onCompleteSession,
}: {
  sessions: BrowserHandoffSessionDto[];
  onOpenSession: (sessionId: string) => void;
  onCompleteSession: (sessionId: string) => void;
}) {
  const waiting = sessions.filter((s) => s.status === "waiting_for_user");
  if (waiting.length === 0) return null;

  return (
    <div className="brw-handoff-banner-stack">
      {waiting.map((s) => (
        <div key={s.session_id} className="brw-handoff-banner">
          <div className="brw-handoff-banner-head">
            <span className="brw-handoff-dot waiting" />
            <span className="brw-handoff-title">{s.title}</span>
            {s.project_id && (
              <span className="brw-handoff-badge project">{s.project_id}</span>
            )}
            <span className="brw-handoff-badge node">{s.node_label}</span>
            <span className="brw-handoff-badge backend">{s.backend}</span>
          </div>
          <div className="brw-handoff-reason">{s.reason}</div>
          <div className="brw-handoff-actions">
            {s.interactive_stream && (
              <button
                type="button"
                className="primary-btn brw-sm-btn"
                onClick={() => onOpenSession(s.session_id)}
              >
                Open Live Browser
              </button>
            )}
            {!s.interactive_stream && (
              <button
                type="button"
                className="primary-btn brw-sm-btn"
                onClick={() => onOpenSession(s.session_id)}
              >
                Open Handoff Controls
              </button>
            )}
            {s.oauth_url && (
              <a
                className="mini-btn brw-link-btn"
                href={s.oauth_url}
                target="_blank"
                rel="noreferrer"
              >
                Open OAuth URL ↗
              </a>
            )}
            <button
              type="button"
              className="mini-btn"
              onClick={() => onCompleteSession(s.session_id)}
            >
              Done — Resume
            </button>
          </div>
        </div>
      ))}
    </div>
  );
}

function formatSafeHandoffUrl(raw: string): string {
  try {
    const u = new URL(raw);
    const base = `${u.origin}${u.pathname}`;
    return base.length > 96 ? `${base.slice(0, 93)}…` : base;
  } catch {
    return raw.length > 96 ? `${raw.slice(0, 93)}…` : raw;
  }
}

/** Studio Ops tab card showing active & recent Live Browser Handoff sessions. */
export function BrowserHandoffOpsList({
  sessions,
  onOpenSession,
  onCompleteSession,
  onCloseSession,
}: {
  sessions: BrowserHandoffSessionDto[];
  onOpenSession: (sessionId: string) => void;
  onCompleteSession: (sessionId: string) => void;
  onCloseSession: (sessionId: string) => void;
}) {
  const activeSessions = sessions.filter((s) => s.status !== "closed");
  const closedSessions = sessions.filter((s) => s.status === "closed");
  if (activeSessions.length === 0 && closedSessions.length === 0) return null;

  return (
    <div className="card">
      <div className="card-title">
        <span>Live Browser Handoffs ({activeSessions.length})</span>
      </div>
      {activeSessions.length === 0 ? (
        <div className="wb-empty-xs">No active browser handoffs.</div>
      ) : (
        <div className="brw-handoff-list">
          {activeSessions.map((s) => (
            <div key={s.session_id} className={`brw-handoff-row status-${s.status}`}>
              <div className="brw-handoff-banner-head">
                <span className={`brw-handoff-dot ${s.status}`} />
                <span className="brw-handoff-title">{s.title}</span>
                {s.project_id && (
                  <span className="brw-handoff-badge project">{s.project_id}</span>
                )}
                <span className="brw-handoff-badge node">{s.node_label}</span>
                <span className="brw-handoff-badge backend">{s.backend}</span>
                <span className={`brw-handoff-badge status-${s.status}`}>{s.status}</span>
              </div>
              <div className="brw-handoff-reason">{s.reason}</div>
              {s.current_url && (
                <div className="brw-handoff-url" title="Query parameters redacted">
                  {formatSafeHandoffUrl(s.current_url)}
                </div>
              )}
              <div className="brw-handoff-actions">
                <button
                  type="button"
                  className="primary-btn brw-sm-btn"
                  onClick={() => onOpenSession(s.session_id)}
                >
                  {s.interactive_stream ? "Open Live Browser" : "Open Controls"}
                </button>
                {s.oauth_url && (
                  <a
                    className="mini-btn brw-link-btn"
                    href={s.oauth_url}
                    target="_blank"
                    rel="noreferrer"
                  >
                    OAuth URL ↗
                  </a>
                )}
                {s.status === "waiting_for_user" && (
                  <button
                    type="button"
                    className="mini-btn"
                    onClick={() => onCompleteSession(s.session_id)}
                  >
                    Done
                  </button>
                )}
                <button
                  type="button"
                  className="mini-btn"
                  onClick={() => onCloseSession(s.session_id)}
                >
                  Close
                </button>
              </div>
            </div>
          ))}
        </div>
      )}
      {closedSessions.length > 0 && (
        <details style={{ marginTop: 8 }}>
          <summary className="wb-meta-xs" style={{ cursor: "pointer" }}>
            Closed handoffs ({closedSessions.length})
          </summary>
          <div className="brw-handoff-list" style={{ marginTop: 6, opacity: 0.72 }}>
            {closedSessions.slice(0, 5).map((s) => (
              <div key={s.session_id} className="brw-handoff-row status-closed">
                <div className="brw-handoff-banner-head">
                  <span className="brw-handoff-dot closed" />
                  <span className="brw-handoff-title">{s.title}</span>
                  <span className="brw-handoff-badge node">{s.node_label}</span>
                  <span className="brw-handoff-badge status-closed">closed</span>
                </div>
              </div>
            ))}
          </div>
        </details>
      )}
    </div>
  );
}

/** Interactive Live Browser Takeover Modal (remote Chromium CDP screenshot + mouse/keyboard + OAuth callback relay). */
export function BrowserHandoffModal({
  session,
  onCloseModal,
  onSessionUpdated,
  onSessionExpired,
}: {
  session: BrowserHandoffSessionDto | null;
  onCloseModal: () => void;
  onSessionUpdated: (session: BrowserHandoffSessionDto) => void;
  onSessionExpired?: (sessionId: string) => void;
}) {
  const [frame, setFrame] = useState<BrowserHandoffFrameDto | null>(null);
  const [loadingFrame, setLoadingFrame] = useState(false);
  const [busyAction, setBusyAction] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [urlInput, setUrlInput] = useState("");
  const [textInput, setTextInput] = useState("");
  const [oauthCallbackInput, setOauthCallbackInput] = useState("");
  const [oauthStatus, setOauthStatus] = useState<string | null>(null);
  const [autoRefresh, setAutoRefresh] = useState(true);
  const [verifyingAuth, setVerifyingAuth] = useState(false);
  const [copiedDeviceCode, setCopiedDeviceCode] = useState(false);
  const imgRef = useRef<HTMLImageElement | null>(null);

  const sessionId = session?.session_id ?? null;

  const handlePossibleExpiry = useCallback(
    (err: unknown): boolean => {
      const msg = err instanceof Error ? err.message : String(err);
      if (msg.includes("unknown browser handoff session")) {
        setAutoRefresh(false);
        setErrorMsg(
          "This browser handoff session expired (for example after a daemon restart). Start a fresh handoff to continue."
        );
        if (sessionId && onSessionExpired) {
          onSessionExpired(sessionId);
        }
        return true;
      }
      setErrorMsg(msg);
      return false;
    },
    [sessionId, onSessionExpired]
  );

  const verifyAuth = useCallback(async () => {
    if (!sessionId || !session?.harness) return;
    setVerifyingAuth(true);
    try {
      const res = await bridgeApi.verifyBrowserHandoffAuth(sessionId);
      onSessionUpdated(res.session);
      if (res.session.auth_status === "verified") {
        setOauthStatus(
          res.session.completion_note || "Credentials verified and auth latch cleared."
        );
        setAutoRefresh(false);
      } else if (res.session.auth_error) {
        setErrorMsg(res.session.auth_error);
      }
    } catch (err) {
      handlePossibleExpiry(err);
    } finally {
      setVerifyingAuth(false);
    }
  }, [sessionId, session?.harness, onSessionUpdated, handlePossibleExpiry]);

  const refreshFrame = useCallback(async () => {
    if (!sessionId) return;
    setLoadingFrame(true);
    try {
      const res = await bridgeApi.captureBrowserHandoffFrame(sessionId);
      setFrame(res.frame);
      if (res.frame.current_url) {
        const safeUrl = formatSafeHandoffUrl(res.frame.current_url);
        setUrlInput((prev) => (prev ? prev : safeUrl));
      }
      if (session?.harness && res.frame.status === "completed" && session.auth_status !== "verified") {
        void verifyAuth();
      }
      setErrorMsg(null);
    } catch (err) {
      handlePossibleExpiry(err);
    } finally {
      setLoadingFrame(false);
    }
  }, [sessionId, session?.harness, session?.auth_status, handlePossibleExpiry, verifyAuth]);

  useEffect(() => {
    setFrame(null);
    setErrorMsg(session?.auth_error ?? null);
    setOauthStatus(null);
    setCopiedDeviceCode(false);
    setUrlInput(
      session?.current_url
        ? formatSafeHandoffUrl(session.current_url)
        : session?.target_url
          ? formatSafeHandoffUrl(session.target_url)
          : ""
    );
    if (session?.interactive_stream) {
      void refreshFrame();
    }
  }, [session?.session_id, session?.interactive_stream, refreshFrame]);

  useEffect(() => {
    if (!session || session.status !== "waiting_for_user") {
      return;
    }
    if (session.interactive_stream && autoRefresh) {
      const timer = window.setInterval(() => {
        void refreshFrame();
      }, 1500);
      return () => window.clearInterval(timer);
    }
    if (session.harness && !session.interactive_stream) {
      const timer = window.setInterval(() => {
        void verifyAuth();
      }, 3000);
      return () => window.clearInterval(timer);
    }
  }, [session, autoRefresh, refreshFrame, verifyAuth]);

  if (!session) return null;

  const sendInput = async (input: BrowserHandoffInput) => {
    if (busyAction) return;
    setBusyAction(true);
    setErrorMsg(null);
    try {
      const res = await bridgeApi.dispatchBrowserHandoffInput(session.session_id, input);
      setFrame(res.frame);
      if (res.frame.current_url) {
        setUrlInput(res.frame.current_url);
      }
    } catch (err) {
      handlePossibleExpiry(err);
    } finally {
      setBusyAction(false);
    }
  };

  const mapPointerCoords = (e: React.MouseEvent<HTMLImageElement>) => {
    const el = imgRef.current;
    if (!el || !frame) return null;
    const rect = el.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;
    const x = ((e.clientX - rect.left) / rect.width) * (frame.width || 1280);
    const y = ((e.clientY - rect.top) / rect.height) * (frame.height || 800);
    return { x: Math.round(x), y: Math.round(y) };
  };

  const handleImageClick = (e: React.MouseEvent<HTMLImageElement>) => {
    const coords = mapPointerCoords(e);
    if (!coords) return;
    void sendInput({ action: "click", x: coords.x, y: coords.y });
  };

  const handleImageDoubleClick = (e: React.MouseEvent<HTMLImageElement>) => {
    const coords = mapPointerCoords(e);
    if (!coords) return;
    void sendInput({ action: "double_click", x: coords.x, y: coords.y });
  };

  const handleImageContextMenu = (e: React.MouseEvent<HTMLImageElement>) => {
    e.preventDefault();
    const coords = mapPointerCoords(e);
    if (!coords) return;
    void sendInput({ action: "right_click", x: coords.x, y: coords.y });
  };

  const handleImageWheel = (e: React.WheelEvent<HTMLImageElement>) => {
    const coords = mapPointerCoords(e);
    if (!coords) return;
    void sendInput({
      action: "scroll",
      x: coords.x,
      y: coords.y,
      delta_x: Math.round(e.deltaX),
      delta_y: Math.round(e.deltaY),
    });
  };

  const handleNavigate = (e: React.FormEvent) => {
    e.preventDefault();
    if (!urlInput.trim()) return;
    void sendInput({ action: "navigate", url: urlInput.trim() });
  };

  const handleTypeText = (e: React.FormEvent) => {
    e.preventDefault();
    if (!textInput) return;
    const toSend = textInput;
    setTextInput("");
    void sendInput({ action: "type_text", text: toSend });
  };

  const handleRelayOAuth = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!oauthCallbackInput.trim()) return;
    setBusyAction(true);
    setOauthStatus(null);
    setErrorMsg(null);
    try {
      const res = await bridgeApi.relayBrowserOAuthCallback(
        session.session_id,
        oauthCallbackInput.trim()
      );
      setOauthStatus(res.message);
      setOauthCallbackInput("");
      if (session.harness) {
        window.setTimeout(() => {
          void verifyAuth();
        }, 1200);
      }
    } catch (err) {
      handlePossibleExpiry(err);
    } finally {
      setBusyAction(false);
    }
  };

  const handleComplete = async () => {
    setBusyAction(true);
    try {
      const res = await bridgeApi.completeBrowserHandoff(
        session.session_id,
        "Completed by user in Studio Live Browser Handoff"
      );
      onSessionUpdated(res.session);
      onCloseModal();
    } catch (err) {
      if (handlePossibleExpiry(err)) {
        onCloseModal();
      }
    } finally {
      setBusyAction(false);
    }
  };

  const handleCloseSession = async () => {
    setBusyAction(true);
    try {
      const res = await bridgeApi.closeBrowserHandoff(session.session_id);
      onSessionUpdated(res.session);
      onCloseModal();
    } catch (err) {
      if (handlePossibleExpiry(err)) {
        onCloseModal();
      }
    } finally {
      setBusyAction(false);
    }
  };

  return (
    <div className="brw-modal-backdrop" onClick={onCloseModal}>
      <div className="brw-modal-shell" onClick={(e) => e.stopPropagation()}>
        <div className="brw-modal-header">
          <div className="brw-handoff-banner-head">
            <span className={`brw-handoff-dot ${session.status}`} />
            <strong>{session.title}</strong>
            <span className="brw-handoff-badge node">{session.node_label}</span>
            <span className="brw-handoff-badge backend">{session.backend}</span>
            {session.harness && (
              <span className="brw-handoff-badge">{session.harness}</span>
            )}
            {session.auth_status && (
              <span className={`brw-handoff-badge status-${session.auth_status}`}>
                {session.auth_status}
              </span>
            )}
            {session.cdp_port && (
              <span className="brw-handoff-badge">CDP :{session.cdp_port}</span>
            )}
          </div>
          <button type="button" className="mini-btn" onClick={onCloseModal}>
            Hide
          </button>
        </div>

        <div className="brw-modal-subbar">{session.reason}</div>

        <form className="brw-nav-bar" onSubmit={handleNavigate}>
          <button
            type="button"
            className="mini-btn"
            disabled={busyAction}
            onClick={() => void sendInput({ action: "back" })}
            title="Back"
          >
            ←
          </button>
          <button
            type="button"
            className="mini-btn"
            disabled={busyAction}
            onClick={() => void sendInput({ action: "forward" })}
            title="Forward"
          >
            →
          </button>
          <button
            type="button"
            className="mini-btn"
            disabled={busyAction}
            onClick={() => void sendInput({ action: "reload" })}
            title="Reload page"
          >
            ↻
          </button>
          <input
            type="text"
            className="brw-url-input"
            value={urlInput}
            onChange={(e) => setUrlInput(e.target.value)}
            placeholder="https://…"
          />
          <button type="submit" className="mini-btn" disabled={busyAction || !urlInput.trim()}>
            Go
          </button>
          <button
            type="button"
            className="mini-btn"
            disabled={loadingFrame}
            onClick={() => void refreshFrame()}
          >
            {loadingFrame ? "…" : "Snap"}
          </button>
          <label className="brw-live-toggle">
            <input
              type="checkbox"
              checked={autoRefresh}
              onChange={(e) => setAutoRefresh(e.target.checked)}
            />
            Live
          </label>
        </form>

        <div className="brw-viewport-wrap">
          {frame && frame.image_base64 ? (
            <img
              ref={imgRef}
              className="brw-viewport-img"
              src={`data:${frame.mime_type};base64,${frame.image_base64}`}
              alt={frame.page_title || session.title}
              onClick={handleImageClick}
              onDoubleClick={handleImageDoubleClick}
              onContextMenu={handleImageContextMenu}
              onWheel={handleImageWheel}
              draggable={false}
            />
          ) : (
            <div className="brw-viewport-empty">
              {loadingFrame
                ? `Capturing live Chromium viewport from ${session.node_label}…`
                : `Click "Snap" to load live Chromium viewport from ${session.node_label}, or use the OAuth link & callback relay below.`}
            </div>
          )}
        </div>

        <form className="brw-input-bar" onSubmit={handleTypeText}>
          <input
            type="text"
            className="brw-text-input"
            value={textInput}
            onChange={(e) => setTextInput(e.target.value)}
            placeholder="Type text into focused field (click field on screen first)…"
          />
          <button type="submit" className="mini-btn" disabled={busyAction || !textInput}>
            Send Text
          </button>
          {["Enter", "Tab", "Backspace", "Escape", "Ctrl+a"].map((k) => (
            <button
              key={k}
              type="button"
              className="mini-btn"
              disabled={busyAction}
              onClick={() => void sendInput({ action: "key_press", key: k })}
            >
              {k}
            </button>
          ))}
        </form>

        <form className="brw-oauth-bar" onSubmit={handleRelayOAuth}>
          {session.device_code && (
            <div className="brw-oauth-head" style={{ marginBottom: 6 }}>
              <span>
                One-time device code: <strong><code>{session.device_code}</code></strong>
              </span>
              <button
                type="button"
                className="mini-btn"
                onClick={() => {
                  void navigator.clipboard?.writeText(session.device_code!);
                  setCopiedDeviceCode(true);
                  window.setTimeout(() => setCopiedDeviceCode(false), 1800);
                }}
              >
                {copiedDeviceCode ? "Copied" : "Copy Code"}
              </button>
            </div>
          )}
          <div className="brw-oauth-head">
            <span>
              OAuth Callback Relay → <strong>{session.node_label}</strong>
              {session.callback_port ? ` (127.0.0.1:${session.callback_port})` : " (loopback)"}
            </span>
            {session.oauth_url && (
              <a
                className="mini-btn brw-link-btn"
                href={session.oauth_url}
                target="_blank"
                rel="noreferrer"
              >
                Open OAuth URL in BrowserOS / Host Browser ↗
              </a>
            )}
          </div>
          <div className="brw-oauth-row">
            <input
              type="text"
              className="brw-text-input"
              value={oauthCallbackInput}
              onChange={(e) => setOauthCallbackInput(e.target.value)}
              placeholder={`Paste http://localhost:${session.callback_port ?? 1455}/auth/callback?code=… or code#state`}
            />
            <button
              type="submit"
              className="mini-btn"
              disabled={busyAction || !oauthCallbackInput.trim()}
            >
              Relay to {session.node_label}
            </button>
          </div>
          {oauthStatus && <div className="brw-oauth-ok">{oauthStatus}</div>}
        </form>

        {errorMsg && <div className="ops-runner-error">{errorMsg}</div>}

        <div className="brw-modal-footer">
          <span className="ops-runner-hint">
            {frame?.page_title
              ? `${frame.page_title} · ${frame.width}×${frame.height}`
              : `Session ${session.session_id}`}
          </span>
          <div className="brw-handoff-actions">
            <button
              type="button"
              className="mini-btn"
              disabled={busyAction}
              onClick={() => void handleCloseSession()}
            >
              Close Session
            </button>
            {session.harness && session.status === "waiting_for_user" && (
              <button
                type="button"
                className="mini-btn"
                disabled={verifyingAuth || busyAction}
                onClick={() => void verifyAuth()}
              >
                {verifyingAuth ? "Verifying…" : "Verify Auth"}
              </button>
            )}
            <button
              type="button"
              className="primary-btn brw-sm-btn"
              disabled={busyAction}
              onClick={() => void handleComplete()}
            >
              {session.auth_status === "verified" ? "Done" : "I'm Done — Resume Ops"}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
