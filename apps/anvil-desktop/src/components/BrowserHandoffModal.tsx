import React, { useCallback, useEffect, useRef, useState } from "react";
import { desktopApi } from "../ipc";
import type { BrowserHandoffFrameDto, BrowserHandoffInput, BrowserHandoffSessionDto } from "../types";
import { isUnknownHandoffError } from "../utils/pendingReply";
import { RefreshIcon, XIcon } from "./AnvilIcon";

interface BrowserHandoffModalProps {
  session: BrowserHandoffSessionDto | null;
  onClose: () => void;
  onSessionUpdated?: (session: BrowserHandoffSessionDto) => void;
  onComplete: (sessionId: string) => Promise<void>;
  onDismissSession: (sessionId: string) => Promise<void>;
}

function redactDisplayUrl(raw: string): string {
  try {
    const u = new URL(raw);
    const host = u.hostname.toLowerCase();
    if (host === "localhost" || host === "127.0.0.1" || host === "[::1]") {
      return `${u.origin}${u.pathname}${u.search ? "?[redacted]" : ""}`;
    }
    return `${u.origin}${u.pathname}`;
  } catch {
    return raw.split("?")[0];
  }
}

export const BrowserHandoffModal: React.FC<BrowserHandoffModalProps> = ({
  session,
  onClose,
  onSessionUpdated,
  onComplete,
  onDismissSession,
}) => {
  const [frame, setFrame] = useState<BrowserHandoffFrameDto | null>(null);
  const [loading, setLoading] = useState(false);
  const [verifying, setVerifying] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [expired, setExpired] = useState(false);
  const [navUrl, setNavUrl] = useState("");
  const [typeInput, setTypeInput] = useState("");
  const [oauthCallback, setOauthCallback] = useState("");
  const [oauthStatus, setOauthStatus] = useState<string | null>(null);
  const [copiedCode, setCopiedCode] = useState(false);
  const imgRef = useRef<HTMLImageElement | null>(null);

  const handleHandoffError = useCallback((e: unknown) => {
    if (isUnknownHandoffError(e)) {
      setExpired(true);
      setError(
        "This browser handoff session expired (for example after a daemon restart). Close this window and ask the agent to open a fresh sign-in handoff if still needed."
      );
    } else {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  const verifyAuth = useCallback(async () => {
    if (!session || !session.harness || expired) return;
    setVerifying(true);
    try {
      const updated = await desktopApi.verifyHandoffAuth(session.session_id);
      onSessionUpdated?.(updated);
      if (updated.auth_status === "verified") {
        setOauthStatus(updated.completion_note || "Credentials verified and auth latch cleared.");
      } else if (updated.auth_error) {
        setError(updated.auth_error);
      }
    } catch (e) {
      handleHandoffError(e);
    } finally {
      setVerifying(false);
    }
  }, [session, expired, onSessionUpdated, handleHandoffError]);

  const capture = useCallback(async () => {
    if (!session || !session.interactive_stream) return;
    setLoading(true);
    setError(null);
    try {
      const next = await desktopApi.captureHandoffFrame(session.session_id);
      setFrame(next);
      if (next.current_url) setNavUrl(redactDisplayUrl(next.current_url));
      if (next.error) setError(next.error);
      if (session.harness && next.status === "completed" && session.auth_status !== "verified") {
        void verifyAuth();
      }
    } catch (e) {
      handleHandoffError(e);
    } finally {
      setLoading(false);
    }
  }, [session, handleHandoffError, verifyAuth]);

  useEffect(() => {
    if (!session) {
      setFrame(null);
      setExpired(false);
      setError(null);
      return;
    }
    setExpired(false);
    setError(session.auth_error ?? null);
    setOauthStatus(null);
    setCopiedCode(false);
    setNavUrl(redactDisplayUrl(session.current_url || session.target_url || ""));
  }, [session?.session_id]);

  useEffect(() => {
    if (!session || expired || session.status !== "waiting_for_user") return;
    if (session.interactive_stream) {
      void capture();
      const timer = window.setInterval(() => {
        void capture();
      }, 2500);
      return () => window.clearInterval(timer);
    }
    if (session.harness) {
      const timer = window.setInterval(() => {
        void verifyAuth();
      }, 3000);
      return () => window.clearInterval(timer);
    }
  }, [session, expired, capture, verifyAuth]);

  if (!session) return null;

  const sendInput = async (input: BrowserHandoffInput) => {
    if (expired) return;
    setError(null);
    try {
      const next = await desktopApi.dispatchHandoffInput(session.session_id, input);
      setFrame(next);
      if (next.current_url) setNavUrl(redactDisplayUrl(next.current_url));
      if (next.error) setError(next.error);
    } catch (e) {
      handleHandoffError(e);
    }
  };

  const handleImageClick = (e: React.MouseEvent<HTMLImageElement>) => {
    const img = imgRef.current;
    if (!img || !frame || expired) return;
    const rect = img.getBoundingClientRect();
    const x = ((e.clientX - rect.left) / rect.width) * frame.width;
    const y = ((e.clientY - rect.top) / rect.height) * frame.height;
    void sendInput({ action: "click", x, y });
  };

  const handleRelayOauth = async () => {
    if (!oauthCallback.trim() || expired) return;
    setError(null);
    setOauthStatus(null);
    try {
      await desktopApi.relayHandoffOauth(session.session_id, oauthCallback.trim());
      setOauthCallback("");
      setOauthStatus("OAuth callback relayed to target node.");
      if (session.harness) {
        window.setTimeout(() => {
          void verifyAuth();
        }, 1200);
      }
    } catch (e) {
      handleHandoffError(e);
    }
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal-card modal-xl"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-label={`Live Browser Handoff — ${session.title}`}
      >
        <div className="modal-head">
          <div>
            <div className="modal-title-row">
              <span className="needs-you-dot" />
              <h2 className="modal-title">{session.title}</h2>
              {session.project_id && (
                <span className="mono-chip">{session.project_id}</span>
              )}
              <span className="mono-chip">{session.node_label}</span>
              <span className="mono-chip">{session.backend}</span>
              {session.harness && (
                <span className="mono-chip">{session.harness}</span>
              )}
              {session.auth_status && (
                <span
                  className={`mono-chip ${session.auth_status === "verified" ? "emerald" : ""}`}
                >
                  {session.auth_status}
                </span>
              )}
            </div>
            <p className="modal-subtitle">{session.reason}</p>
          </div>
          <div className="modal-head-actions">
            {!expired && session.harness && session.status === "waiting_for_user" && (
              <button
                type="button"
                className="btn-ghost-sm"
                disabled={verifying}
                onClick={() => void verifyAuth()}
              >
                {verifying ? "Verifying…" : "Verify Auth"}
              </button>
            )}
            {!expired && (
              <button
                type="button"
                className="btn-primary-sm"
                onClick={() => void onComplete(session.session_id).then(onClose)}
              >
                {session.auth_status === "verified" ? "Done" : "Done — Resume Agent"}
              </button>
            )}
            <button
              type="button"
              className={expired ? "btn-primary-sm" : "btn-ghost-sm"}
              onClick={() => void onDismissSession(session.session_id).then(onClose)}
            >
              {expired ? "Dismiss Expired Session" : "Close Session"}
            </button>
            <button type="button" className="icon-btn" onClick={onClose} aria-label="Close">
              <XIcon size={16} />
            </button>
          </div>
        </div>

        {error && <div className="modal-alert error">{error}</div>}
        {oauthStatus && <div className="modal-alert ok">{oauthStatus}</div>}

        <div className="modal-body handoff-modal-body">
          {!expired && session.interactive_stream && (
            <>
              <div className="handoff-toolbar">
                <button
                  type="button"
                  className="btn-ghost-xs"
                  onClick={() => void sendInput({ action: "back" })}
                >
                  Back
                </button>
                <button
                  type="button"
                  className="btn-ghost-xs"
                  onClick={() => void sendInput({ action: "forward" })}
                >
                  Forward
                </button>
                <button
                  type="button"
                  className="btn-ghost-xs"
                  onClick={() => void sendInput({ action: "reload" })}
                >
                  Reload
                </button>
                <input
                  className="text-input mono-input handoff-url-input"
                  value={navUrl}
                  onChange={(e) => setNavUrl(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && navUrl.trim()) {
                      void sendInput({ action: "navigate", url: navUrl.trim() });
                    }
                  }}
                  placeholder="https://…"
                />
                <button
                  type="button"
                  className="btn-ghost-xs"
                  disabled={loading}
                  onClick={() => void capture()}
                >
                  <RefreshIcon size={12} /> Frame
                </button>
              </div>

              <div className="handoff-stage">
                {frame?.image_base64 ? (
                  <img
                    ref={imgRef}
                    src={`data:${frame.mime_type || "image/png"};base64,${frame.image_base64}`}
                    alt={frame.page_title || session.title}
                    className="handoff-frame-img"
                    onClick={handleImageClick}
                  />
                ) : (
                  <div className="handoff-placeholder">
                    {loading ? "Capturing live browser frame…" : "No frame captured yet."}
                  </div>
                )}
              </div>

              <div className="handoff-input-bar">
                <input
                  className="text-input"
                  value={typeInput}
                  onChange={(e) => setTypeInput(e.target.value)}
                  placeholder="Type text into focused remote field…"
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && typeInput) {
                      const val = typeInput;
                      setTypeInput("");
                      void sendInput({ action: "type_text", text: val });
                    }
                  }}
                />
                <button
                  type="button"
                  className="btn-ghost-sm"
                  disabled={!typeInput}
                  onClick={() => {
                    const val = typeInput;
                    setTypeInput("");
                    void sendInput({ action: "type_text", text: val });
                  }}
                >
                  Type
                </button>
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() => void sendInput({ action: "key_press", key: "Enter" })}
                >
                  Enter
                </button>
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() => void sendInput({ action: "key_press", key: "Tab" })}
                >
                  Tab
                </button>
              </div>
            </>
          )}

          {!expired && (session.oauth_url || session.callback_port != null || session.device_code) && (
            <div className="oauth-relay-card">
              <div className="section-label">OAuth Callback Relay</div>
              {session.device_code && (
                <div className="oauth-url-row">
                  <span>Device code:</span>
                  <code className="oauth-url-code">{session.device_code}</code>
                  <button
                    type="button"
                    className="btn-ghost-xs"
                    onClick={() => {
                      void navigator.clipboard?.writeText(session.device_code!);
                      setCopiedCode(true);
                      window.setTimeout(() => setCopiedCode(false), 1800);
                    }}
                  >
                    {copiedCode ? "Copied" : "Copy Code"}
                  </button>
                </div>
              )}
              {session.oauth_url && (
                <div className="oauth-url-row">
                  <code className="oauth-url-code">{redactDisplayUrl(session.oauth_url)}</code>
                  <button
                    type="button"
                    className="btn-ghost-xs"
                    onClick={() => void desktopApi.openExternalUrl(session.oauth_url!)}
                  >
                    Open URL ↗
                  </button>
                </div>
              )}
              <div className="handoff-input-bar">
                <input
                  className="text-input mono-input"
                  value={oauthCallback}
                  onChange={(e) => setOauthCallback(e.target.value)}
                  placeholder={`Paste http://localhost:${session.callback_port ?? "PORT"}/… or code#state`}
                />
                <button
                  type="button"
                  className="btn-primary-sm"
                  disabled={!oauthCallback.trim()}
                  onClick={() => void handleRelayOauth()}
                >
                  Relay Callback
                </button>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
