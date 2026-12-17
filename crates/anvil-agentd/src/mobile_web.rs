//! Embedded mobile-first PWA chat interface served directly by `anvil-agentd` at `/mobile`.
//!
//! Speaks the canonical `/v1/*` mobile chat slice (`/v1/pair/claim`, `/v1/health`, `/v1/cluster`,
//! `/v1/chat/timeline`, `/v1/chat/pending`, `/v1/rpc`, `/v1/ws`) with zero build steps so an
//! iPhone or Android browser can connect immediately to any peer daemon (Leader or Follower)
//! for manual chat testing alongside the native UniFFI + SwiftUI iOS client.

use axum::http::header;
use axum::response::IntoResponse;

pub async fn mobile_chat_html() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        MOBILE_CHAT_HTML,
    )
}

const MOBILE_FAVICON_PNG: &[u8] =
    include_bytes!("../../../apps/excalidraw-bridge/public/favicon.png");
const MOBILE_ICON_192_PNG: &[u8] =
    include_bytes!("../../../apps/excalidraw-bridge/public/icon-192.png");

pub async fn mobile_favicon_png() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        MOBILE_FAVICON_PNG,
    )
}

pub async fn mobile_icon_192_png() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        MOBILE_ICON_192_PNG,
    )
}

pub async fn mobile_manifest_json() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "application/manifest+json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        MOBILE_MANIFEST_JSON,
    )
}

const MOBILE_MANIFEST_JSON: &str = r##"{
  "name": "Anvil Agents",
  "short_name": "Anvil",
  "start_url": "/mobile",
  "scope": "/mobile",
  "display": "standalone",
  "background_color": "#0b0e14",
  "theme_color": "#0b0e14",
  "icons": [
    { "src": "/mobile/icon-192.png", "sizes": "192x192", "type": "image/png" },
    { "src": "/mobile/favicon.png", "sizes": "64x64", "type": "image/png" }
  ]
}"##;

const MOBILE_CHAT_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1, maximum-scale=1, viewport-fit=cover" />
  <meta name="apple-mobile-web-app-capable" content="yes" />
  <meta name="apple-mobile-web-app-status-bar-style" content="black-translucent" />
  <meta name="apple-mobile-web-app-title" content="Anvil Agents" />
  <meta name="theme-color" content="#0b0e14" />
  <link rel="icon" type="image/png" href="/mobile/favicon.png" />
  <link rel="apple-touch-icon" href="/mobile/icon-192.png" />
  <link rel="manifest" href="/mobile/manifest.json" />
  <title>Anvil Agents</title>
  <style>
    :root {
      --bg: #0b0e14;
      --surface: #131823;
      --surface-2: #1b2232;
      --border: rgba(255,255,255,0.09);
      --text: #eef2f8;
      --muted: #8f9bb3;
      --accent: #ff7a2f;
      --accent-soft: rgba(255,122,47,0.16);
      --user-bg: #2563eb;
      --assistant-bg: #161c2a;
      --ok: #22c55e;
      --warn: #f59e0b;
      --err: #ef4444;
      --radius: 16px;
    }
    * { box-sizing: border-box; -webkit-tap-highlight-color: transparent; }
    html, body {
      margin: 0; padding: 0; height: 100%; width: 100%;
      background: var(--bg); color: var(--text);
      font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "Segoe UI", Roboto, sans-serif;
      font-size: 15px; line-height: 1.45;
      overscroll-behavior: none;
    }
    #app {
      display: flex; flex-direction: column;
      height: 100dvh; max-width: 780px; margin: 0 auto;
      background: var(--bg);
    }
    header {
      padding: calc(10px + env(safe-area-inset-top)) 14px 10px;
      background: rgba(19, 24, 35, 0.92);
      backdrop-filter: blur(14px); -webkit-backdrop-filter: blur(14px);
      border-bottom: 1px solid var(--border);
      display: flex; align-items: center; justify-content: space-between; gap: 10px;
      flex-shrink: 0;
    }
    .brand { display: flex; flex-direction: column; min-width: 0; }
    .brand-top { display: flex; align-items: center; gap: 8px; font-weight: 700; font-size: 16px; }
    .dot { width: 9px; height: 9px; border-radius: 50%; background: var(--muted); flex-shrink: 0; }
    .dot.ok { background: var(--ok); box-shadow: 0 0 8px rgba(34,197,94,0.6); }
    .dot.warn { background: var(--warn); }
    .dot.err { background: var(--err); }
    .topology {
      font-size: 12px; color: var(--muted);
      white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
    }
    .icon-btn {
      background: var(--surface-2); color: var(--text);
      border: 1px solid var(--border); border-radius: 10px;
      padding: 7px 11px; font-size: 13px; font-weight: 600;
      cursor: pointer; flex-shrink: 0;
    }
    .icon-btn:active { opacity: 0.75; }

    /* Pairing screen */
    #pair-view {
      flex: 1; overflow-y: auto; padding: 24px 18px calc(24px + env(safe-area-inset-bottom));
      display: none; flex-direction: column; justify-content: center; gap: 16px;
    }
    #pair-view.active { display: flex; }
    .card {
      background: var(--surface); border: 1px solid var(--border);
      border-radius: 18px; padding: 18px; display: flex; flex-direction: column; gap: 12px;
    }
    .card h2 { margin: 0; font-size: 19px; }
    .card p { margin: 0; color: var(--muted); font-size: 13.5px; }
    label { display: flex; flex-direction: column; gap: 5px; font-size: 12.5px; color: var(--muted); font-weight: 600; }
    input[type="text"], input[type="url"], input[type="password"] {
      width: 100%; background: var(--bg); color: var(--text);
      border: 1px solid var(--border); border-radius: 11px;
      padding: 11px 12px; font-size: 16px; outline: none;
    }
    input:focus { border-color: var(--accent); }
    .primary-btn {
      background: var(--accent); color: #111; border: none; border-radius: 12px;
      padding: 12px 16px; font-size: 15px; font-weight: 700; cursor: pointer;
    }
    .primary-btn:disabled { opacity: 0.5; }
    .error-banner {
      background: rgba(239,68,68,0.14); border: 1px solid rgba(239,68,68,0.4);
      color: #fecaca; border-radius: 11px; padding: 10px 12px; font-size: 13px; display: none;
    }
    .error-banner.show { display: block; }
    .hint-code {
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 12px;
      background: var(--bg); border: 1px solid var(--border); border-radius: 9px;
      padding: 8px 10px; color: #cbd5e1; overflow-x: auto;
    }

    /* Chat screen */
    #chat-view { display: none; flex: 1; flex-direction: column; min-height: 0; }
    #chat-view.active { display: flex; }

    #pending-bar {
      display: none; flex-direction: column; gap: 8px;
      padding: 10px 12px; background: rgba(245, 158, 11, 0.1);
      border-bottom: 1px solid rgba(245, 158, 11, 0.28); flex-shrink: 0;
      max-height: 32vh; overflow-y: auto;
    }
    #pending-bar.show { display: flex; }
    .pending-card {
      background: var(--surface); border: 1px solid rgba(245,158,11,0.35);
      border-radius: 12px; padding: 10px 12px; display: flex; flex-direction: column; gap: 6px;
    }
    .pending-title { font-size: 12.5px; font-weight: 700; color: #fcd34d; }
    .pending-q { font-size: 13.5px; color: var(--text); }
    .choice-row { display: flex; flex-wrap: wrap; gap: 6px; margin-top: 2px; }
    .choice-btn {
      background: var(--accent-soft); color: #ffd4b8;
      border: 1px solid rgba(255,122,47,0.45); border-radius: 999px;
      padding: 6px 12px; font-size: 13px; font-weight: 600; cursor: pointer;
    }

    #timeline {
      flex: 1; overflow-y: auto; padding: 12px 12px 16px;
      display: flex; flex-direction: column; gap: 10px;
      -webkit-overflow-scrolling: touch;
    }
    #load-older {
      align-self: center; display: none;
      background: var(--surface-2); color: var(--muted);
      border: 1px solid var(--border); border-radius: 999px;
      padding: 6px 14px; font-size: 12.5px; font-weight: 600; cursor: pointer;
    }
    #load-older.show { display: inline-block; }
    .empty-state {
      margin: auto; text-align: center; color: var(--muted); max-width: 300px;
      padding: 24px 12px; font-size: 14px;
    }
    .msg-row { display: flex; flex-direction: column; max-width: 88%; gap: 4px; }
    .msg-row.user { align-self: flex-end; align-items: flex-end; }
    .msg-row.assistant { align-self: flex-start; align-items: flex-start; max-width: 94%; }
    .bubble {
      padding: 10px 13px; border-radius: var(--radius);
      word-break: break-word; overflow-wrap: anywhere;
    }
    .msg-row.user .bubble {
      background: var(--user-bg); color: #fff; border-bottom-right-radius: 5px;
      white-space: pre-wrap;
    }
    .msg-row.assistant .bubble {
      background: var(--assistant-bg); border: 1px solid var(--border);
      border-bottom-left-radius: 5px;
    }
    .msg-meta {
      font-size: 11px; color: var(--muted); display: flex; align-items: center; gap: 6px;
      padding: 0 4px;
    }
    .retry-btn {
      background: none; border: none; color: #fca5a5; text-decoration: underline;
      font-size: 11.5px; padding: 0; cursor: pointer;
    }

    /* Markdown inside assistant bubbles */
    .md p { margin: 0 0 8px; }
    .md p:last-child { margin-bottom: 0; }
    .md code {
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 13px;
      background: rgba(255,255,255,0.08); padding: 1px 5px; border-radius: 5px;
    }
    .md pre {
      background: #090c12; border: 1px solid var(--border); border-radius: 10px;
      padding: 10px; overflow-x: auto; margin: 8px 0; font-size: 12.5px;
    }
    .md pre code { background: none; padding: 0; }
    .md ul, .md ol { margin: 4px 0 8px; padding-left: 20px; }
    .md a { color: #93c5fd; }

    /* Queue receipt cards */
    .receipt {
      margin-top: 6px; width: 100%;
      background: #101624; border: 1px solid rgba(255,122,47,0.34);
      border-radius: 13px; padding: 10px 12px; display: flex; flex-direction: column; gap: 6px;
    }
    .receipt-head { display: flex; justify-content: space-between; align-items: center; gap: 8px; }
    .receipt-proj { font-weight: 700; font-size: 13px; color: #ffad7a; }
    .receipt-badge {
      font-size: 11px; font-weight: 700; text-transform: uppercase; letter-spacing: 0.03em;
      padding: 2px 8px; border-radius: 999px; background: var(--accent-soft); color: #ffd4b8;
    }
    .receipt-goal { font-weight: 600; font-size: 13.5px; }
    .receipt-understood { font-size: 12.5px; color: var(--muted); }
    .receipt-items { list-style: none; margin: 2px 0 0; padding: 0; display: flex; flex-direction: column; gap: 4px; }
    .receipt-items li {
      display: flex; justify-content: space-between; gap: 8px; font-size: 12.5px;
      padding: 4px 8px; background: rgba(255,255,255,0.03); border-radius: 8px;
    }
    .receipt-next { font-size: 12px; color: #93c5fd; }

    /* Activity pill */
    #activity-bar {
      display: none; align-items: center; gap: 8px;
      padding: 6px 14px; font-size: 12.5px; color: #ffd4b8;
      background: rgba(255,122,47,0.09); border-top: 1px solid rgba(255,122,47,0.22);
      flex-shrink: 0;
    }
    #activity-bar.show { display: flex; }
    .pulse {
      width: 7px; height: 7px; border-radius: 50%; background: var(--accent);
      animation: pulse 1.2s infinite ease-in-out;
    }
    @keyframes pulse { 0%,100% { opacity: 0.35; transform: scale(0.85); } 50% { opacity: 1; transform: scale(1.15); } }

    /* Live Ops Code Stream drawer */
    #ops-stream-bar {
      display: none; flex-direction: column; gap: 6px;
      padding: 8px 10px; background: #090d16;
      border-top: 1px solid rgba(56, 189, 248, 0.28);
      max-height: 36vh; overflow-y: auto; flex-shrink: 0;
    }
    #ops-stream-bar.show { display: flex; }
    .ops-bar-head {
      display: flex; align-items: center; justify-content: space-between; gap: 8px;
      font-size: 11.5px; font-weight: 700; color: #bae6fd;
    }
    .ops-bar-actions { display: flex; align-items: center; gap: 6px; }
    .ops-mini-btn {
      background: var(--surface-2); color: var(--muted);
      border: 1px solid var(--border); border-radius: 8px;
      padding: 3px 8px; font-size: 11px; font-weight: 600; cursor: pointer;
    }
    .ops-stop-btn {
      background: rgba(239,68,68,0.2); color: #fecaca;
      border: 1px solid rgba(239,68,68,0.5); border-radius: 8px;
      padding: 2px 8px; font-size: 11px; font-weight: 700; cursor: pointer;
    }
    .ops-run-card {
      background: #0d1322; border: 1px solid rgba(148,163,184,0.2);
      border-radius: 10px; overflow: hidden;
    }
    .ops-run-card.running { border-color: rgba(34,197,94,0.55); }
    .ops-run-card.failed, .ops-run-card.timed_out { border-color: rgba(239,68,68,0.5); }
    .ops-run-head {
      display: flex; align-items: center; justify-content: space-between; gap: 6px;
      padding: 5px 8px; background: #131b2e; border-bottom: 1px solid rgba(148,163,184,0.12);
      font-size: 11px;
    }
    .ops-run-meta { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
    .ops-run-node { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-weight: 700; color: #38bdf8; }
    .ops-run-lang { background: rgba(148,163,184,0.16); color: #cbd5e1; border-radius: 999px; padding: 1px 6px; font-size: 10px; font-weight: 700; text-transform: uppercase; }
    .ops-run-status { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 10px; color: var(--muted); }
    .ops-run-status.running { color: #4ade80; font-weight: 700; }
    .ops-run-status.failed, .ops-run-status.timed_out { color: #f87171; font-weight: 700; }
    .ops-run-preview-wrap {
      border-bottom: 1px solid rgba(148,163,184,0.1);
      background: #0a101d;
    }
    .ops-run-preview-bar {
      display: flex; align-items: center; justify-content: space-between; gap: 6px;
      padding: 4px 8px;
    }
    .ops-run-preview {
      flex: 1; min-width: 0; background: transparent; border: 0; padding: 0;
      text-align: left; cursor: pointer;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 10.5px; color: #94a3b8;
      white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
    }
    .ops-run-preview-actions { display: inline-flex; align-items: center; gap: 4px; flex-shrink: 0; }
    .ops-run-preview-btn {
      border: 1px solid rgba(148,163,184,0.28); background: rgba(30,41,59,0.75);
      color: #cbd5e1; border-radius: 5px; padding: 1px 6px; font-size: 10px;
      font-weight: 600; cursor: pointer;
    }
    .ops-run-preview-full {
      margin: 0; padding: 6px 8px 8px; border-top: 1px solid rgba(148,163,184,0.08);
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 10.5px; line-height: 1.45; color: #e2e8f0;
      max-height: 180px; overflow-y: auto;
      white-space: pre-wrap; word-break: break-word; overflow-wrap: anywhere;
    }
    .ops-run-out {
      margin: 0; padding: 7px 8px; font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 11.5px; line-height: 1.4; max-height: 150px; overflow-y: auto;
      white-space: pre-wrap; word-break: break-word; color: #e2e8f0;
    }
    .ops-run-err { color: #fca5a5; }

    /* Target worker host selector bar */
    #worker-bar {
      display: flex; align-items: center; gap: 6px;
      padding: 6px 12px; overflow-x: auto; flex-shrink: 0;
      background: rgba(19, 24, 35, 0.85); border-top: 1px solid var(--border);
      scrollbar-width: none;
    }
    #worker-bar::-webkit-scrollbar { display: none; }
    .worker-label { font-size: 11.5px; color: var(--muted); font-weight: 600; flex-shrink: 0; }
    .worker-chip {
      display: inline-flex; align-items: center; gap: 5px;
      background: var(--surface-2); color: var(--muted);
      border: 1px solid var(--border); border-radius: 999px;
      padding: 4px 10px; font-size: 12px; font-weight: 600;
      cursor: pointer; white-space: nowrap; flex-shrink: 0;
    }
    .worker-chip.active {
      background: var(--accent-soft); color: #ffd4b8;
      border-color: rgba(255,122,47,0.6);
    }
    .worker-dot { width: 6px; height: 6px; border-radius: 50%; background: var(--muted); }
    .worker-dot.online { background: var(--ok); }

    /* Composer */
    #composer {
      padding: 8px 10px calc(10px + env(safe-area-inset-bottom));
      background: var(--surface); border-top: 1px solid var(--border);
      display: flex; align-items: flex-end; gap: 8px; flex-shrink: 0;
    }
    #composer textarea {
      flex: 1; resize: none; max-height: 130px; min-height: 40px;
      background: var(--bg); color: var(--text);
      border: 1px solid var(--border); border-radius: 20px;
      padding: 9px 14px; font-family: inherit; font-size: 16px; line-height: 1.35;
      outline: none;
    }
    #composer textarea:focus { border-color: var(--accent); }
    #send-btn {
      background: var(--accent); color: #111; border: none; border-radius: 50%;
      width: 40px; height: 40px; font-size: 18px; font-weight: 800;
      display: flex; align-items: center; justify-content: center;
      cursor: pointer; flex-shrink: 0;
    }
    #send-btn:disabled { opacity: 0.4; }

    /* Settings sheet */
    #sheet-backdrop {
      position: fixed; inset: 0; background: rgba(0,0,0,0.62);
      display: none; align-items: flex-end; justify-content: center; z-index: 50;
    }
    #sheet-backdrop.show { display: flex; }
    .sheet {
      width: 100%; max-width: 780px; background: var(--surface);
      border-top-left-radius: 20px; border-top-right-radius: 20px;
      border-top: 1px solid var(--border);
      padding: 18px 16px calc(22px + env(safe-area-inset-bottom));
      display: flex; flex-direction: column; gap: 12px;
    }
    .kv { display: flex; justify-content: space-between; gap: 12px; font-size: 13px; }
    .kv span:first-child { color: var(--muted); }
    .kv span:last-child { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; text-align: right; word-break: break-all; }
    .danger-btn {
      background: rgba(239,68,68,0.16); color: #fecaca;
      border: 1px solid rgba(239,68,68,0.42); border-radius: 12px;
      padding: 11px; font-weight: 700; cursor: pointer;
    }

    /* Live Browser Handoff banner & interactive sheet */
    #handoff-bar {
      display: none; flex-direction: column; gap: 6px; padding: 8px 10px;
      background: rgba(124, 58, 237, 0.14); border-top: 1px solid rgba(139, 92, 246, 0.4);
      flex-shrink: 0;
    }
    #handoff-bar.show { display: flex; }
    .handoff-card { display: flex; flex-direction: column; gap: 6px; font-size: 13px; }
    .handoff-row { display: flex; align-items: center; flex-wrap: wrap; gap: 6px; }
    .handoff-pill {
      font-size: 11px; font-weight: 700; padding: 2px 7px; border-radius: 999px;
      background: rgba(139, 92, 246, 0.25); color: #ddd6fe;
    }
    .handoff-btn {
      background: var(--accent); color: #111; border: none; border-radius: 9px;
      padding: 6px 10px; font-size: 12px; font-weight: 700; cursor: pointer; text-decoration: none;
    }
    .handoff-btn.ghost {
      background: var(--surface); color: var(--text); border: 1px solid var(--border);
    }
    #handoff-backdrop {
      position: fixed; inset: 0; background: rgba(0,0,0,0.75);
      display: none; align-items: center; justify-content: center; z-index: 60; padding: 10px;
    }
    #handoff-backdrop.show { display: flex; }
    .handoff-modal {
      width: 100%; max-width: 780px; max-height: 92vh; overflow-y: auto;
      background: var(--surface); border: 1px solid var(--border); border-radius: 16px;
      padding: 12px; display: flex; flex-direction: column; gap: 8px;
    }
    .handoff-img-wrap {
      background: #0b1120; border: 1px solid var(--border); border-radius: 10px;
      overflow: hidden; min-height: 220px; display: flex; align-items: center; justify-content: center;
    }
    .handoff-img { width: 100%; height: auto; display: block; cursor: crosshair; }
    .handoff-input {
      flex: 1; min-width: 140px; background: var(--bg); color: var(--text);
      border: 1px solid var(--border); border-radius: 9px; padding: 7px 10px; font-size: 13px;
    }

    /* Inline Structured Question Prompt Cards */
    .qp-card {
      margin-top: 8px; padding: 10px 11px; border-radius: 12px;
      background: rgba(15, 23, 42, 0.72); border: 1px solid rgba(99, 102, 241, 0.35);
      border-left: 3px solid #818cf8; display: flex; flex-direction: column; gap: 8px;
    }
    .gd-card {
      margin-top: 8px; padding: 10px 11px; border-radius: 12px;
      background: rgba(15, 23, 42, 0.78); border: 1px solid rgba(245, 158, 11, 0.42);
      display: flex; flex-direction: column; gap: 6px; font-size: 13px;
    }
    .gd-card.status-completed { border-color: rgba(52, 211, 153, 0.45); }
    .gd-card.status-vetoed, .gd-card.status-failed, .gd-card.status-skipped { border-color: rgba(148, 163, 184, 0.35); }
    .gd-card.status-dispatched { border-color: rgba(56, 189, 248, 0.45); }
    .gd-head { display: flex; align-items: center; justify-content: space-between; gap: 8px; font-size: 11px; }
    .gd-label { color: #cbd5e1; font-weight: 700; }
    .gd-badge { font-size: 10px; font-weight: 700; padding: 2px 7px; border-radius: 999px; background: rgba(245, 158, 11, 0.18); color: #fcd34d; }
    .gd-badge.status-completed { background: rgba(52, 211, 153, 0.18); color: #34d399; }
    .gd-badge.status-dispatched { background: rgba(56, 189, 248, 0.18); color: #38bdf8; }
    .gd-badge.status-vetoed, .gd-badge.status-failed, .gd-badge.status-skipped { background: rgba(148, 163, 184, 0.18); color: #cbd5e1; }
    .gd-title { font-weight: 700; color: #f8fafc; font-size: 13px; }
    .gd-rationale { font-size: 12px; color: var(--muted); line-height: 1.38; }
    .gd-meta { font-size: 11px; color: #94a3b8; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }
    .gd-actions { display: flex; gap: 8px; flex-wrap: wrap; margin-top: 2px; }
    .gd-btn { border: none; border-radius: 8px; padding: 6px 11px; font-size: 12px; font-weight: 700; cursor: pointer; }
    .gd-btn.veto { background: rgba(239, 68, 68, 0.2); color: #fecaca; border: 1px solid rgba(239, 68, 68, 0.45); }
    .gd-btn.run { background: rgba(56, 189, 248, 0.22); color: #bae6fd; border: 1px solid rgba(56, 189, 248, 0.45); }
    .gd-btn:disabled { opacity: 0.55; cursor: not-allowed; }
    .qp-card.source-builder_harness.status-pending {
      border-color: rgba(245, 158, 11, 0.45); border-left-color: #f59e0b;
    }
    .qp-card.status-answered, .qp-card.status-answered_by_pm {
      border-color: rgba(52, 211, 153, 0.4); border-left-color: #34d399;
    }
    .qp-card.status-dismissed, .qp-card.status-expired {
      border-color: var(--border); border-left-color: var(--muted); opacity: 0.78;
    }
    .qp-head { display: flex; align-items: center; justify-content: space-between; gap: 6px; font-size: 11px; }
    .qp-src { font-weight: 700; color: var(--muted); letter-spacing: 0.02em; }
    .qp-badge {
      font-size: 10px; font-weight: 700; padding: 2px 7px; border-radius: 999px;
      background: rgba(129, 140, 248, 0.2); color: #c7d2fe;
    }
    .qp-card.source-builder_harness .qp-badge.status-pending { background: rgba(245, 158, 11, 0.2); color: #fcd34d; }
    .qp-badge.status-answered, .qp-badge.status-answered_by_pm { background: rgba(52, 211, 153, 0.2); color: #6ee7b7; }
    .qp-badge.status-dismissed, .qp-badge.status-expired { background: rgba(148, 163, 184, 0.16); color: var(--muted); }
    .qp-title { font-size: 13.5px; font-weight: 700; color: var(--text); line-height: 1.3; }
    .qp-summary { font-size: 12px; color: var(--muted); line-height: 1.4; }
    .qp-q { display: flex; flex-direction: column; gap: 6px; padding-top: 2px; }
    .qp-qhead { display: flex; flex-wrap: wrap; align-items: baseline; gap: 6px; }
    .qp-qtag {
      font-size: 10px; font-weight: 700; text-transform: uppercase; padding: 1px 6px;
      border-radius: 4px; background: rgba(148, 163, 184, 0.16); color: var(--muted);
    }
    .qp-qtext { font-size: 13px; font-weight: 600; color: var(--text); }
    .qp-qhint { font-size: 10.5px; color: var(--muted); margin-left: auto; }
    .qp-opt {
      display: flex; align-items: flex-start; gap: 8px; width: 100%; text-align: left;
      padding: 8px 10px; border-radius: 9px; border: 1px solid var(--border);
      background: rgba(30, 41, 59, 0.72); color: var(--text); cursor: pointer;
    }
    .qp-opt.selected { border-color: #34d399; background: rgba(52, 211, 153, 0.12); }
    .qp-mark {
      width: 16px; height: 16px; flex-shrink: 0; margin-top: 1px;
      display: inline-flex; align-items: center; justify-content: center;
      border: 1.5px solid var(--muted); font-size: 10px; font-weight: 800; color: #052e16;
    }
    .qp-mark.single { border-radius: 999px; }
    .qp-mark.multi { border-radius: 4px; }
    .qp-mark.checked { border-color: #34d399; background: #34d399; }
    .qp-opt-body { display: flex; flex-direction: column; gap: 2px; flex: 1; min-width: 0; }
    .qp-opt-label { font-size: 13px; font-weight: 600; }
    .qp-rec {
      font-size: 10px; font-weight: 700; padding: 1px 6px; border-radius: 999px;
      background: rgba(52, 211, 153, 0.18); color: #6ee7b7; margin-left: 6px;
    }
    .qp-opt-desc { font-size: 11.5px; color: var(--muted); line-height: 1.35; }
    .qp-other-input {
      width: 100%; background: var(--bg); color: var(--text);
      border: 1px solid var(--border); border-radius: 8px; padding: 8px 10px; font-size: 13px;
    }
    .qp-actions { display: flex; gap: 8px; align-items: center; padding-top: 2px; }
    .qp-submit {
      background: #10b981; color: #022c22; border: none; border-radius: 9px;
      padding: 7px 12px; font-size: 12.5px; font-weight: 700; cursor: pointer;
    }
    .qp-submit:disabled { opacity: 0.4; cursor: not-allowed; }
    .qp-dismiss {
      background: transparent; color: var(--muted); border: 1px solid var(--border);
      border-radius: 9px; padding: 7px 10px; font-size: 12px; font-weight: 600; cursor: pointer;
    }
    .qp-err { font-size: 12px; color: #fca5a5; }
    .qp-chips { display: flex; flex-wrap: wrap; gap: 5px; }
    .qp-chip {
      font-size: 12px; font-weight: 600; padding: 2px 8px; border-radius: 7px;
      background: rgba(52, 211, 153, 0.16); color: #6ee7b7; border: 1px solid rgba(52, 211, 153, 0.3);
    }
    .qp-foot { font-size: 11px; color: var(--muted); border-top: 1px dashed var(--border); padding-top: 5px; }

    /* Chat Aside Advisor (Slide-up read-only side discussion) */
    .header-actions { display: flex; align-items: center; gap: 7px; }
    .aside-header-btn {
      display: inline-flex; align-items: center; gap: 5px;
      background: rgba(167, 139, 250, 0.14); color: #ddd6fe;
      border: 1px solid rgba(167, 139, 250, 0.42); border-radius: 10px;
      padding: 6px 10px; font-size: 12.5px; font-weight: 700; cursor: pointer;
    }
    .aside-header-btn .aside-dot {
      width: 7px; height: 7px; border-radius: 999px; background: #a78bfa;
      box-shadow: 0 0 8px rgba(167, 139, 250, 0.85);
    }
    .aside-header-btn .aside-badge {
      background: rgba(167, 139, 250, 0.34); color: #f5f3ff;
      font-size: 10.5px; padding: 0 5px; border-radius: 999px;
    }
    .msg-aside-link, .qp-aside-btn {
      background: rgba(167, 139, 250, 0.11); color: #c4b5fd;
      border: 1px solid rgba(167, 139, 250, 0.32); border-radius: 7px;
      padding: 2px 7px; font-size: 11px; font-weight: 600; cursor: pointer;
    }
    .qp-aside-btn { padding: 7px 10px; border-radius: 9px; font-size: 12px; }
    #aside-backdrop {
      position: fixed; inset: 0; background: rgba(0, 0, 0, 0.64);
      display: none; align-items: flex-end; justify-content: center; z-index: 45;
    }
    #aside-backdrop.show { display: flex; }
    .aside-sheet {
      width: 100%; max-width: 780px; height: 84dvh; max-height: 84dvh;
      background: #101320; border-top-left-radius: 20px; border-top-right-radius: 20px;
      border-top: 1px solid rgba(167, 139, 250, 0.35);
      display: flex; flex-direction: column; overflow: hidden;
      padding-bottom: env(safe-area-inset-bottom);
    }
    .aside-sheet-head {
      padding: 12px 14px 10px; border-bottom: 1px solid var(--border);
      display: flex; align-items: center; justify-content: space-between; gap: 8px;
      flex-shrink: 0;
    }
    .aside-sheet-title { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
    .aside-sheet-title-row { display: flex; align-items: center; gap: 6px; font-size: 14.5px; font-weight: 700; }
    .aside-ro-pill {
      font-size: 10px; font-weight: 700; padding: 1px 6px; border-radius: 999px;
      background: rgba(167, 139, 250, 0.16); color: #ddd6fe; border: 1px solid rgba(167, 139, 250, 0.38);
    }
    .aside-sheet-sub { font-size: 11px; color: var(--muted); }
    .aside-thread-bar { padding: 8px 14px; border-bottom: 1px solid var(--border); flex-shrink: 0; }
    .aside-thread-select {
      width: 100%; background: var(--surface); color: var(--text);
      border: 1px solid var(--border); border-radius: 9px; padding: 7px 10px; font-size: 13px;
    }
    .aside-anchor-box {
      margin: 8px 14px 0; padding: 8px 10px; border-radius: 10px;
      background: rgba(167, 139, 250, 0.08); border: 1px solid rgba(167, 139, 250, 0.28);
      font-size: 12px; color: var(--muted); flex-shrink: 0;
    }
    .aside-anchor-box strong { color: #e9d5ff; }
    .aside-anchor-excerpt {
      margin-top: 4px; max-height: 60px; overflow-y: auto; white-space: pre-wrap; color: var(--text); opacity: 0.85;
    }
    #aside-body {
      flex: 1; overflow-y: auto; padding: 12px 14px; display: flex; flex-direction: column; gap: 10px;
      -webkit-overflow-scrolling: touch;
    }
    .aside-starters { display: flex; flex-direction: column; gap: 7px; margin-top: 6px; }
    .aside-starter {
      text-align: left; padding: 9px 11px; border-radius: 11px;
      background: var(--surface); border: 1px solid var(--border);
      color: var(--text); font-size: 13px; cursor: pointer;
    }
    .aside-turn {
      padding: 9px 11px; border-radius: 12px; font-size: 14px; line-height: 1.45;
      display: flex; flex-direction: column; gap: 5px;
    }
    .aside-turn.user {
      align-self: flex-end; max-width: 90%; background: rgba(167, 139, 250, 0.22);
      border: 1px solid rgba(167, 139, 250, 0.4); color: #f5f3ff; white-space: pre-wrap;
    }
    .aside-turn.assistant {
      align-self: flex-start; width: 100%; background: var(--surface); border: 1px solid var(--border);
    }
    .aside-turn-meta { font-size: 10.5px; color: var(--muted); display: flex; gap: 6px; flex-wrap: wrap; align-items: center; }
    .aside-turn-author { font-weight: 700; text-transform: uppercase; letter-spacing: 0.04em; color: #c4b5fd; }
    .aside-sources { display: flex; flex-wrap: wrap; gap: 4px; margin-top: 4px; padding-top: 5px; border-top: 1px dashed var(--border); }
    .aside-src-pill {
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 10px;
      padding: 1px 6px; border-radius: 5px; background: rgba(56, 189, 248, 0.12);
      border: 1px solid rgba(56, 189, 248, 0.3); color: #bae6fd;
    }
    .aside-use-btn {
      align-self: flex-start; margin-top: 4px;
      background: rgba(167, 139, 250, 0.14); color: #ddd6fe;
      border: 1px solid rgba(167, 139, 250, 0.38); border-radius: 8px;
      padding: 4px 9px; font-size: 11.5px; font-weight: 600; cursor: pointer;
    }
    #aside-error {
      margin: 0 14px 6px; padding: 7px 10px; border-radius: 9px; display: none;
      background: rgba(239, 68, 68, 0.16); border: 1px solid rgba(239, 68, 68, 0.4); color: #fecaca; font-size: 12px;
    }
    #aside-composer {
      display: flex; align-items: flex-end; gap: 8px; padding: 10px 12px;
      border-top: 1px solid var(--border); background: var(--surface); flex-shrink: 0;
    }
    #aside-input {
      flex: 1; background: var(--bg); color: var(--text); border: 1px solid var(--border);
      border-radius: 14px; padding: 9px 12px; font-size: 15px; font-family: inherit;
      resize: none; max-height: 110px; outline: none;
    }
    #aside-input:focus { border-color: #a78bfa; }
    #aside-send {
      background: #8b5cf6; color: #fff; border: none; border-radius: 999px;
      width: 38px; height: 38px; font-size: 17px; font-weight: 800; cursor: pointer; flex-shrink: 0;
    }
    #aside-send:disabled { opacity: 0.45; }
  </style>
</head>
<body>
<div id="app">
  <header>
    <div class="brand">
      <div class="brand-top">
        <span id="status-dot" class="dot"></span>
        <span>Anvil Agents</span>
      </div>
      <div id="topology" class="topology">Not connected</div>
    </div>
    <div class="header-actions">
      <button id="aside-btn" class="aside-header-btn" type="button" style="display:none;">
        <span class="aside-dot"></span>
        <span>Aside</span>
        <span id="aside-count-badge" class="aside-badge" style="display:none;">0</span>
      </button>
      <button id="settings-btn" class="icon-btn" type="button">Info</button>
    </div>
  </header>

  <section id="pair-view">
    <div class="card">
      <h2>Pair This Phone</h2>
      <p>Connect to your Arch Linux (or any peer) <code>anvil-agentd</code> daemon. Writes automatically forward to the elected leader (e.g. WSL).</p>
      <div id="pair-error" class="error-banner"></div>
      <label>
        Daemon URL
        <input id="input-url" type="url" autocomplete="off" autocapitalize="none" spellcheck="false" />
      </label>
      <label>
        One-Time Pairing Code
        <input id="input-code" type="text" placeholder="XXXX-XXXX" autocomplete="off" autocapitalize="characters" />
      </label>
      <label>
        Device Name
        <input id="input-label" type="text" value="iPhone" autocomplete="off" />
      </label>
      <button id="pair-btn" class="primary-btn" type="button">Pair &amp; Connect</button>
      <div class="hint-code">anvil-agentd pair --label "iPhone" --surface mobile</div>
    </div>

    <div class="card">
      <h2 style="font-size:15px;">Or Use Existing Bearer Token</h2>
      <label>
        Bearer Token
        <input id="input-token" type="password" placeholder="anv_..." autocomplete="off" />
      </label>
      <button id="token-btn" class="icon-btn" type="button" style="padding:11px;">Connect with Token</button>
    </div>
  </section>

  <section id="chat-view">
    <div id="pending-bar"></div>
    <div id="timeline">
      <button id="load-older" type="button">Load earlier messages</button>
      <div id="empty-state" class="empty-state">Connected. Send a message below to chat with your Anvil leader daemon.</div>
    </div>
    <div id="handoff-bar"></div>
    <div id="ops-stream-bar"></div>
    <div id="activity-bar"><span class="pulse"></span><span id="activity-text">Thinking…</span></div>
    <div id="worker-bar"><span class="worker-label">Work on:</span></div>
    <form id="composer" autocomplete="off">
      <textarea id="msg-input" rows="1" placeholder="Message Anvil…"></textarea>
      <button id="send-btn" type="submit" aria-label="Send">↑</button>
    </form>
  </section>
</div>

<div id="handoff-backdrop">
  <div class="handoff-modal">
    <div class="handoff-row" style="justify-content:space-between;">
      <strong id="hm-title">Live Browser Handoff</strong>
      <button id="hm-hide" class="handoff-btn ghost" type="button">Hide</button>
    </div>
    <div id="hm-reason" style="font-size:12px;color:var(--muted);"></div>
    <div class="handoff-img-wrap">
      <img id="hm-img" class="handoff-img" alt="Remote Browser Viewport" style="display:none;" />
      <div id="hm-empty" style="font-size:12px;color:var(--muted);padding:20px;text-align:center;">Loading live viewport…</div>
    </div>
    <div class="handoff-row">
      <input id="hm-text" class="handoff-input" type="text" placeholder="Type text into focused field…" />
      <button id="hm-type" class="handoff-btn" type="button">Type</button>
      <button id="hm-enter" class="handoff-btn ghost" type="button">Enter</button>
      <button id="hm-snap" class="handoff-btn ghost" type="button">Snap</button>
    </div>
    <div class="handoff-row">
      <input id="hm-oauth" class="handoff-input" type="text" placeholder="Paste http://localhost:1455/… callback URL" />
      <button id="hm-relay" class="handoff-btn ghost" type="button">Relay OAuth</button>
    </div>
    <div id="hm-status" style="font-size:12px;color:var(--muted);"></div>
    <div class="handoff-row" style="justify-content:flex-end;">
      <a id="hm-oauth-link" class="handoff-btn ghost" target="_blank" rel="noreferrer" style="display:none;">Open OAuth URL ↗</a>
      <button id="hm-done" class="handoff-btn" type="button">I'm Done — Resume</button>
    </div>
  </div>
</div>

<div id="aside-backdrop">
  <div class="aside-sheet" role="dialog" aria-label="Chat Aside Advisor">
    <div class="aside-sheet-head">
      <div class="aside-sheet-title">
        <div class="aside-sheet-title-row">
          <span>Aside Advisor</span>
          <span class="aside-ro-pill">Read-Only · Live + Code</span>
        </div>
        <div class="aside-sheet-sub">Discuss right here without touching main chat or cards</div>
      </div>
      <div style="display:flex;gap:6px;align-items:center;">
        <button id="aside-new-btn" class="icon-btn" type="button" style="padding:5px 8px;font-size:12px;">+ New</button>
        <button id="aside-clear-btn" class="icon-btn" type="button" style="padding:5px 8px;font-size:12px;display:none;">Clear</button>
        <button id="aside-close-btn" class="icon-btn" type="button" style="padding:5px 9px;font-size:12px;">Done</button>
      </div>
    </div>
    <div id="aside-thread-bar" class="aside-thread-bar" style="display:none;">
      <select id="aside-thread-select" class="aside-thread-select"></select>
    </div>
    <div id="aside-anchor-box" class="aside-anchor-box" style="display:none;"></div>
    <div id="aside-body"></div>
    <div id="aside-error"></div>
    <form id="aside-composer" autocomplete="off">
      <textarea id="aside-input" rows="1" placeholder="Ask Aside Advisor anything…"></textarea>
      <button id="aside-send" type="submit" aria-label="Ask Aside">↑</button>
    </form>
  </div>
</div>

<div id="sheet-backdrop">
  <div class="sheet">
    <div style="display:flex;justify-content:space-between;align-items:center;">
      <strong>Daemon &amp; Cluster Info</strong>
      <button id="close-sheet" class="icon-btn" type="button">Done</button>
    </div>
    <div class="kv"><span>Target Daemon</span><span id="info-url">-</span></div>
    <div class="kv"><span>Node / Role</span><span id="info-node">-</span></div>
    <div class="kv"><span>Elected Leader</span><span id="info-leader">-</span></div>
    <div class="kv"><span>Head Cursor</span><span id="info-cursor">-</span></div>
    <div class="kv"><span>LLM Model</span><span id="info-llm">-</span></div>
    <div class="kv"><span>Device</span><span id="info-device">-</span></div>
    <button id="reconnect-btn" class="icon-btn" type="button" style="padding:11px;">Reconnect &amp; Sync</button>
    <button id="unpair-btn" class="danger-btn" type="button">Disconnect &amp; Clear Credentials</button>
  </div>
</div>

<script>
(() => {
  const STORAGE_KEY = "anvil_mobile_chat_v1";
  const DEST = "local_chat";

  const $ = (id) => document.getElementById(id);
  const state = {
    baseUrl: window.location.origin,
    token: "",
    localOpenAuth: false,
    deviceLabel: "iPhone",
    ws: null,
    reconnectTimer: null,
    reconnectDelay: 1000,
    headCursor: { term: 0, seq: 0 },
    oldestSeq: null,
    hasMore: false,
    loadingOlder: false,
    entries: new Map(), // key -> normalized message
    opsRuns: new Map(), // `${exec_id}:${node_id}` -> live ops stream
    opsExpandedCmdKeys: new Set(),
    opsDismissedBeforeMs: 0,
    handoffs: new Map(), // session_id -> BrowserHandoffSessionDto
    goalDispatches: new Map(), // dispatch_id -> GoalDispatchDto
    activeHandoffId: null,
    activeHandoffFrame: null,
    handoffTimer: null,
    pendingReplies: [],
    cluster: null,
    health: null,
    targetWorker: null,
    activeProfileId: "main",
    draftsByProfile: new Map(),
    asideThreads: [],
    activeAsideThreadId: null,
    asideAnchor: { kind: "chat" },
    asideBusy: false,
    phase: "disconnected",
  };

  function uuid() {
    if (crypto && crypto.randomUUID) return crypto.randomUUID();
    return "m-" + Date.now().toString(36) + "-" + Math.random().toString(36).slice(2, 10);
  }

  function loadCreds() {
    let hasCodeInHash = false;
    try {
      const raw = localStorage.getItem(STORAGE_KEY);
      if (raw) {
        const parsed = JSON.parse(raw);
        if (parsed.baseUrl) state.baseUrl = parsed.baseUrl;
        if (parsed.token) state.token = parsed.token;
        if (parsed.deviceLabel) state.deviceLabel = parsed.deviceLabel;
        if (parsed.targetWorker) state.targetWorker = parsed.targetWorker;
      }
    } catch {}
    // Support pre-filled pairing code via URL fragment `#code=XXXX-XXXX`
    const hash = new URLSearchParams(window.location.hash.replace(/^#/, ""));
    const code = hash.get("code");
    if (code) {
      hasCodeInHash = true;
      state.baseUrl = window.location.origin;
      $("input-code").value = code.toUpperCase();
      history.replaceState(null, "", window.location.pathname);
    } else if (!state.token) {
      state.baseUrl = window.location.origin;
    }
    $("input-url").value = state.baseUrl;
    $("input-label").value = state.deviceLabel;
    return hasCodeInHash;
  }

  function saveCreds() {
    localStorage.setItem(STORAGE_KEY, JSON.stringify({
      baseUrl: state.baseUrl,
      token: state.token,
      deviceLabel: state.deviceLabel,
      targetWorker: state.targetWorker,
    }));
  }

  function clearCreds() {
    localStorage.removeItem(STORAGE_KEY);
    state.token = "";
  }

  function showError(msg) {
    const el = $("pair-error");
    if (!msg) { el.classList.remove("show"); el.textContent = ""; return; }
    el.textContent = msg;
    el.classList.add("show");
  }

  function setView(mode) {
    $("pair-view").classList.toggle("active", mode === "pair");
    $("chat-view").classList.toggle("active", mode === "chat");
  }

  function setPhase(phase) {
    state.phase = phase;
    const dot = $("status-dot");
    dot.className = "dot " + (phase === "connected" ? "ok" : phase === "reconnecting" || phase === "connecting" ? "warn" : "err");
    renderTopology();
  }

  function renderTopology() {
    const topo = $("topology");
    if (!state.token && !state.localOpenAuth) {
      topo.textContent = "Pair to connect";
      return;
    }
    const selfLabel = state.cluster?.self_node?.label || state.health?.node?.label || "daemon";
    const roleObj = state.cluster?.role || state.health?.role;
    const roleName = typeof roleObj === "string" ? roleObj : (roleObj?.role || "node");
    let leaderLabel = "";
    if (roleName === "follower") {
      const lid = state.cluster?.leader_id || roleObj?.leader_id;
      const peer = (state.cluster?.peers || []).find((p) => p.node_id === lid);
      leaderLabel = roleObj?.leader_label || peer?.label || state.cluster?.leader_addr || lid || "leader";
    }
    const prefix = state.phase === "connected" ? "" : `[${state.phase}] `;
    if (roleName === "follower" && leaderLabel) {
      topo.textContent = `${prefix}${selfLabel} (follower) → leader ${leaderLabel}`;
    } else if (roleName === "leader") {
      topo.textContent = `${prefix}${selfLabel} (leader)`;
    } else {
      topo.textContent = `${prefix}${selfLabel}`;
    }

    $("info-url").textContent = state.baseUrl;
    $("info-node").textContent = `${selfLabel} (${roleName})`;
    $("info-leader").textContent = roleName === "leader" ? `${selfLabel} (this node)` : (leaderLabel || state.cluster?.leader_addr || "-");
    $("info-cursor").textContent = `t${state.headCursor.term}:s${state.headCursor.seq}`;
    $("info-llm").textContent = state.health ? `${state.health.llm_provider} / ${state.health.llm_model}` : "-";
    $("info-device").textContent = state.token
      ? (state.deviceLabel || "-")
      : (state.localOpenAuth ? `Local mode (${state.health?.auth_mode || "local"})` : "-");
    renderWorkerBar();
  }

  function shortPlatformBadge(plat) {
    if (!plat) return "";
    const env = (plat.environment || "").toLowerCase();
    const os = (plat.os || "").toLowerCase();
    const caps = (plat.capabilities || []).map((c) => String(c).toLowerCase());
    const base = env === "macos" || os === "macos" || os === "darwin" ? "mac"
      : env === "wsl" ? "wsl"
      : env === "archlinux" || env === "arch" ? "arch"
      : env || os || "";
    if (caps.includes("ios") || caps.includes("xcode")) return base ? `${base}·ios` : "ios";
    if (caps.includes("gpu") || caps.includes("cuda")) return base ? `${base}·gpu` : "gpu";
    return base;
  }

  function renderWorkerBar() {
    const bar = $("worker-bar");
    if (!bar) return;
    bar.innerHTML = `<span class="worker-label">Node:</span>`;
    const hosts = [];
    if (state.cluster?.self_node) {
      const r = typeof state.cluster.role === "string" ? state.cluster.role : (state.cluster.role?.role || "node");
      hosts.push({
        label: state.cluster.self_node.label || state.cluster.self_node.node_id,
        role: r,
        online: true,
        badge: shortPlatformBadge(state.cluster.self_platform || state.health?.platform),
      });
    }
    for (const p of state.cluster?.peers || []) {
      if (state.cluster?.self_node && p.node_id === state.cluster.self_node.node_id) continue;
      hosts.push({
        label: p.label || p.node_id,
        role: p.role || "peer",
        online: !!p.online,
        badge: shortPlatformBadge(p.platform),
      });
    }

    const mkChip = (label, display, online, active, onClick) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "worker-chip" + (active ? " active" : "");
      if (online !== null) {
        const dot = document.createElement("span");
        dot.className = "worker-dot" + (online ? " online" : "");
        btn.appendChild(dot);
      }
      const txt = document.createElement("span");
      txt.textContent = display;
      btn.appendChild(txt);
      btn.onclick = onClick;
      return btn;
    };

    bar.appendChild(mkChip(null, "Auto", null, !state.targetWorker, () => {
      state.targetWorker = null;
      saveCreds();
      renderWorkerBar();
    }));

    for (const h of hosts) {
      const badge = h.badge ? ` · ${h.badge}` : "";
      bar.appendChild(mkChip(h.label, `${h.label}${badge}`, h.online, state.targetWorker === h.label, () => {
        state.targetWorker = h.label;
        saveCreds();
        renderWorkerBar();
      }));
    }
  }

  function authHeaders() {
    const h = { "Content-Type": "application/json" };
    if (state.token) h["Authorization"] = "Bearer " + state.token;
    return h;
  }

  async function apiGet(path) {
    const res = await fetch(state.baseUrl.replace(/\/$/, "") + path, { headers: authHeaders() });
    if (res.status === 401) throw new Error("UNAUTHORIZED");
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return res.json();
  }

  async function apiRpc(requestObj, idempotencyKey) {
    const frame = {
      request_id: "mob-" + uuid().slice(0, 10),
      ...(idempotencyKey ? { idempotency_key: idempotencyKey } : {}),
      ...requestObj,
    };
    const res = await fetch(state.baseUrl.replace(/\/$/, "") + "/v1/rpc", {
      method: "POST",
      headers: authHeaders(),
      body: JSON.stringify(frame),
    });
    if (res.status === 401) throw new Error("UNAUTHORIZED");
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return res.json();
  }

  function escapeHtml(s) {
    return String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  }

  function renderMarkdown(raw) {
    const text = String(raw || "").replace(/\r\n?/g, "\n");
    const blocks = [];
    const fenceRe = /```([a-zA-Z0-9_-]*)\n([\s\S]*?)```/g;
    let lastIdx = 0;
    let m;
    while ((m = fenceRe.exec(text)) !== null) {
      if (m.index > lastIdx) blocks.push({ kind: "text", body: text.slice(lastIdx, m.index) });
      blocks.push({ kind: "code", lang: m[1], body: m[2] });
      lastIdx = fenceRe.lastIndex;
    }
    if (lastIdx < text.length) blocks.push({ kind: "text", body: text.slice(lastIdx) });

    return blocks.map((b) => {
      if (b.kind === "code") {
        return `<pre><code>${escapeHtml(b.body.replace(/\n$/, ""))}</code></pre>`;
      }
      return b.body.split(/\n{2,}/).filter((p) => p.trim()).map((para) => {
        const lines = para.split("\n");
        if (lines.every((l) => /^\s*[-*•]\s+/.test(l))) {
          return "<ul>" + lines.map((l) => `<li>${inlineMd(l.replace(/^\s*[-*•]\s+/, ""))}</li>`).join("") + "</ul>";
        }
        return `<p>${lines.map(inlineMd).join("<br/>")}</p>`;
      }).join("");
    }).join("");
  }

  function inlineMd(line) {
    let s = escapeHtml(line);
    s = s.replace(/`([^`]+)`/g, "<code>$1</code>");
    s = s.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
    s = s.replace(/\*([^*]+)\*/g, "<em>$1</em>");
    s = s.replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/g, '<a href="$2" target="_blank" rel="noopener noreferrer">$1</a>');
    return s;
  }

  function renderWidget(w) {
    if (!w || w.widget !== "queue_receipt") return "";
    const isDone = w.status === "completed";
    const statusLabel = isDone ? "✓ Completed" : w.status.replace(/_/g, " ");
    const items = Array.isArray(w.items) && (w.items.length >= 2 || (isDone && w.items.length >= 1))
      ? `<ul class="receipt-items">${w.items.map((it) => `<li><span>${escapeHtml(it.title)}</span><span style="color:${it.status === "completed" ? "#34d399" : "var(--muted)"}">${escapeHtml(it.status.replace(/_/g, " "))}</span></li>`).join("")}</ul>`
      : "";
    const next = w.next_step ? `<div class="receipt-next">${isDone ? "Status" : "Next"}: ${escapeHtml(w.next_step)}</div>` : "";
    return `<div class="receipt"${isDone ? ' style="border-color:rgba(52,211,153,0.45)"' : ""}>
      <div class="receipt-head">
        <span class="receipt-proj">${escapeHtml(w.project_name || w.project_id)}</span>
        <span class="receipt-badge"${isDone ? ' style="background:rgba(52,211,153,0.18);color:#34d399"' : ""}>${escapeHtml(statusLabel)}</span>
      </div>
      <div class="receipt-goal">${escapeHtml(w.goal)}</div>
      <div class="receipt-understood">${escapeHtml(w.understood)}</div>
      ${items}
      ${next}
    </div>`;
  }

  function renderGoalDispatchNode(w) {
    const live = w.dispatch_id ? state.goalDispatches.get(w.dispatch_id) : null;
    const status = (live && live.status) || w.status || "pending_veto";
    const isPending = status === "pending_veto" || status === "awaiting_approval";
    const statusLabel =
      status === "pending_veto" ? "Pending Veto"
      : status === "awaiting_approval" ? "Awaiting Approval"
      : status === "dispatched" ? "Dispatched"
      : status === "completed" ? "✓ Completed"
      : status === "vetoed" ? "Stopped / Vetoed"
      : status === "failed" ? "Failed"
      : status === "skipped" ? "Skipped"
      : String(status).replace(/_/g, " ");

    const card = document.createElement("div");
    card.className = `gd-card status-${status}`;

    const head = document.createElement("div");
    head.className = "gd-head";
    const label = document.createElement("span");
    label.className = "gd-label";
    label.textContent = `Quota Strategist · ${w.goal_title || "Global Goal"}`;
    const badge = document.createElement("span");
    badge.className = `gd-badge status-${status}`;
    badge.textContent = statusLabel;
    head.appendChild(label);
    head.appendChild(badge);
    card.appendChild(head);

    const title = document.createElement("div");
    title.className = "gd-title";
    title.textContent = `${w.title || "Goal task"} → ${w.project_id || ""}`;
    card.appendChild(title);

    if (w.rationale) {
      const rat = document.createElement("div");
      rat.className = "gd-rationale";
      rat.textContent = w.rationale;
      card.appendChild(rat);
    }

    const metaParts = [
      w.provider,
      w.required_harness,
      w.remaining_percent_label,
      w.reset_countdown_label ? `resets in ${w.reset_countdown_label}` : null,
    ].filter(Boolean);
    if (metaParts.length > 0) {
      const meta = document.createElement("div");
      meta.className = "gd-meta";
      meta.textContent = metaParts.join(" · ");
      card.appendChild(meta);
    }

    if (live && live.resolution_note && !isPending) {
      const note = document.createElement("div");
      note.className = "gd-rationale";
      note.textContent = live.resolution_note;
      card.appendChild(note);
    }

    if (isPending && w.dispatch_id) {
      const actions = document.createElement("div");
      actions.className = "gd-actions";
      const stopBtn = document.createElement("button");
      stopBtn.type = "button";
      stopBtn.className = "gd-btn veto";
      stopBtn.textContent = "Stop / Veto";
      const runBtn = document.createElement("button");
      runBtn.type = "button";
      runBtn.className = "gd-btn run";
      runBtn.textContent = "Run Now";

      stopBtn.onclick = async () => {
        stopBtn.disabled = true;
        runBtn.disabled = true;
        try {
          const updated = await apiPost(
            `/v1/goals/dispatches/${encodeURIComponent(w.dispatch_id)}/veto`,
            { reason: "Stopped from Mobile Web" }
          );
          if (updated && updated.id) {
            state.goalDispatches.set(updated.id, updated);
          } else {
            state.goalDispatches.set(w.dispatch_id, { id: w.dispatch_id, status: "vetoed" });
          }
          renderTimeline(false);
        } catch (err) {
          stopBtn.disabled = false;
          runBtn.disabled = false;
        }
      };

      runBtn.onclick = async () => {
        stopBtn.disabled = true;
        runBtn.disabled = true;
        try {
          const updated = await apiPost(
            `/v1/goals/dispatches/${encodeURIComponent(w.dispatch_id)}/run-now`,
            {}
          );
          if (updated && updated.id) {
            state.goalDispatches.set(updated.id, updated);
          } else {
            state.goalDispatches.set(w.dispatch_id, { id: w.dispatch_id, status: "dispatched" });
          }
          renderTimeline(false);
        } catch (err) {
          stopBtn.disabled = false;
          runBtn.disabled = false;
        }
      };

      actions.appendChild(stopBtn);
      actions.appendChild(runBtn);
      card.appendChild(actions);
    }
    return card;
  }

  function applyQuestionPromptUpdate(prompt) {
    if (!prompt || !prompt.prompt_id) return;
    for (const entry of state.entries.values()) {
      if (!Array.isArray(entry.widgets)) continue;
      for (let i = 0; i < entry.widgets.length; i += 1) {
        const w = entry.widgets[i];
        if (w && w.widget === "question_prompt" && w.prompt_id === prompt.prompt_id) {
          entry.widgets[i] = { widget: "question_prompt", ...prompt };
        }
      }
    }
    if (prompt.status !== "pending") {
      state.pendingReplies = state.pendingReplies.filter(
        (p) => !(p.question_prompt && p.question_prompt.prompt_id === prompt.prompt_id)
      );
    }
    renderPending();
    renderTimeline(false);
  }

  function renderQuestionPromptNode(prompt) {
    const isPending = prompt.status === "pending";
    const card = document.createElement("form");
    card.className = `qp-card status-${prompt.status || "pending"} source-${prompt.source || "anvil_agent"}`;

    const head = document.createElement("div");
    head.className = "qp-head";
    const src = document.createElement("span");
    src.className = "qp-src";
    const srcLabel = prompt.source === "builder_harness"
      ? `${String(prompt.harness || "BUILDER").toUpperCase()}${prompt.project_id ? ` · ${prompt.project_id}` : ""}`
      : (prompt.project_id ? `Anvil · ${prompt.project_id}` : "Anvil Question");
    src.textContent = srcLabel;
    const badge = document.createElement("span");
    badge.className = `qp-badge status-${prompt.status || "pending"}`;
    badge.textContent =
      prompt.status === "pending" ? "Needs answer"
      : prompt.status === "answered" ? "✓ Answered"
      : prompt.status === "answered_by_pm" ? "✓ Answered by PM"
      : prompt.status === "dismissed" ? "Dismissed"
      : "Expired";
    head.appendChild(src);
    head.appendChild(badge);
    card.appendChild(head);

    const title = document.createElement("div");
    title.className = "qp-title";
    title.textContent = prompt.title || "Question";
    card.appendChild(title);

    if (prompt.summary) {
      const sum = document.createElement("div");
      sum.className = "qp-summary";
      sum.textContent = prompt.summary;
      card.appendChild(sum);
    }

    const questions = Array.isArray(prompt.questions) ? prompt.questions : [];
    const answersById = new Map();
    for (const a of (prompt.answers || [])) {
      if (a && a.question_id) answersById.set(a.question_id, a);
    }

    const selections = {};
    const otherActive = {};
    const otherText = {};
    let busy = false;
    const errEl = document.createElement("div");
    errEl.className = "qp-err";
    errEl.style.display = "none";

    const submitBtn = document.createElement("button");
    submitBtn.type = "submit";
    submitBtn.className = "qp-submit";
    submitBtn.textContent = prompt.source === "builder_harness" ? "Send to builder" : "Submit answer";

    const dismissBtn = document.createElement("button");
    dismissBtn.type = "button";
    dismissBtn.className = "qp-dismiss";
    dismissBtn.textContent = "Dismiss";

    const syncSubmitDisabled = () => {
      let missing = 0;
      for (const q of questions) {
        const sel = selections[q.id] || [];
        const txt = (otherText[q.id] || "").trim();
        const useOther = (q.options || []).length === 0 || !!otherActive[q.id] || txt.length > 0;
        if (sel.length === 0 && !(useOther && txt.length > 0)) missing += 1;
      }
      submitBtn.disabled = busy || missing > 0;
      dismissBtn.disabled = busy;
    };

    const qContainers = [];
    for (const q of questions) {
      const qBox = document.createElement("div");
      qBox.className = "qp-q";
      const qHead = document.createElement("div");
      qHead.className = "qp-qhead";
      if (q.header) {
        const tag = document.createElement("span");
        tag.className = "qp-qtag";
        tag.textContent = q.header;
        qHead.appendChild(tag);
      }
      const qTxt = document.createElement("span");
      qTxt.className = "qp-qtext";
      qTxt.textContent = q.question;
      qHead.appendChild(qTxt);
      if (isPending) {
        const hint = document.createElement("span");
        hint.className = "qp-qhint";
        hint.textContent = (q.options || []).length === 0
          ? (q.is_secret ? "Secret" : "Text")
          : (q.multi_select ? "Multi-select" : "Select one");
        qHead.appendChild(hint);
      }
      qBox.appendChild(qHead);

      if (isPending) {
        const optButtons = [];
        const otherInput = document.createElement("input");
        otherInput.className = "qp-other-input";
        otherInput.type = q.is_secret ? "password" : "text";
        otherInput.placeholder = q.is_secret ? "Enter secret value…" : "Type your answer…";

        const refreshQ = () => {
          const sel = selections[q.id] || [];
          for (const item of optButtons) {
            const on = item.isOther ? !!otherActive[q.id] : sel.includes(item.label);
            item.btn.classList.toggle("selected", on);
            item.mark.classList.toggle("checked", on);
            item.mark.textContent = on ? (q.multi_select ? "✓" : "●") : "";
          }
          const showInput = (q.options || []).length === 0 || !!otherActive[q.id];
          otherInput.style.display = showInput ? "block" : "none";
          syncSubmitDisabled();
        };

        for (const opt of (q.options || [])) {
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "qp-opt";
          const mark = document.createElement("span");
          mark.className = `qp-mark ${q.multi_select ? "multi" : "single"}`;
          const body = document.createElement("span");
          body.className = "qp-opt-body";
          const top = document.createElement("span");
          const lbl = document.createElement("span");
          lbl.className = "qp-opt-label";
          lbl.textContent = opt.label;
          top.appendChild(lbl);
          if (opt.recommended) {
            const rec = document.createElement("span");
            rec.className = "qp-rec";
            rec.textContent = "Recommended";
            top.appendChild(rec);
          }
          body.appendChild(top);
          if (opt.description) {
            const desc = document.createElement("span");
            desc.className = "qp-opt-desc";
            desc.textContent = opt.description;
            body.appendChild(desc);
          }
          btn.appendChild(mark);
          btn.appendChild(body);
          btn.onclick = () => {
            if (busy) return;
            errEl.style.display = "none";
            const cur = selections[q.id] || [];
            if (q.multi_select) {
              selections[q.id] = cur.includes(opt.label)
                ? cur.filter((x) => x !== opt.label)
                : [...cur, opt.label];
            } else {
              selections[q.id] = [opt.label];
              otherActive[q.id] = false;
            }
            refreshQ();
          };
          optButtons.push({ btn, mark, label: opt.label, isOther: false });
          qBox.appendChild(btn);
        }

        if (q.allow_other !== false || (q.options || []).length === 0) {
          if ((q.options || []).length > 0) {
            const btn = document.createElement("button");
            btn.type = "button";
            btn.className = "qp-opt";
            const mark = document.createElement("span");
            mark.className = `qp-mark ${q.multi_select ? "multi" : "single"}`;
            const lbl = document.createElement("span");
            lbl.className = "qp-opt-label";
            lbl.textContent = "Other (custom answer)";
            btn.appendChild(mark);
            btn.appendChild(lbl);
            btn.onclick = () => {
              if (busy) return;
              errEl.style.display = "none";
              if (!q.multi_select) {
                selections[q.id] = [];
                otherActive[q.id] = true;
              } else {
                otherActive[q.id] = !otherActive[q.id];
              }
              refreshQ();
              if (otherActive[q.id]) otherInput.focus();
            };
            optButtons.push({ btn, mark, label: "", isOther: true });
            qBox.appendChild(btn);
          }
          otherInput.oninput = () => {
            otherText[q.id] = otherInput.value;
            if (!q.multi_select && otherInput.value.length > 0) {
              selections[q.id] = [];
              otherActive[q.id] = true;
            }
            refreshQ();
          };
          qBox.appendChild(otherInput);
        }
        qContainers.push(refreshQ);
      } else {
        const chips = document.createElement("div");
        chips.className = "qp-chips";
        const ans = answersById.get(q.id);
        const vals = ans ? [...(ans.selected || []), ...(ans.other_text ? [ans.other_text] : [])] : [];
        if (prompt.status === "dismissed" || prompt.status === "expired" || vals.length === 0) {
          const muted = document.createElement("span");
          muted.style.cssText = "font-size:12px;color:var(--muted);font-style:italic;";
          muted.textContent = prompt.status === "dismissed" ? "Dismissed" : "Resolved";
          chips.appendChild(muted);
        } else {
          for (const v of vals) {
            const chip = document.createElement("span");
            chip.className = "qp-chip";
            chip.textContent = q.is_secret ? "••••••" : v;
            chips.appendChild(chip);
          }
        }
        qBox.appendChild(chips);
      }
      card.appendChild(qBox);
    }

    card.appendChild(errEl);

    if (isPending) {
      const actions = document.createElement("div");
      actions.className = "qp-actions";
      actions.appendChild(submitBtn);
      const asideBtn = document.createElement("button");
      asideBtn.type = "button";
      asideBtn.className = "qp-aside-btn";
      asideBtn.textContent = "Aside";
      asideBtn.onclick = () =>
        openMobileAside({
          kind: "question",
          prompt_id: prompt.prompt_id,
          project_id: prompt.project_id || null,
          title: prompt.title || "Question Card",
          excerpt: [
            prompt.summary || "",
            ...(questions || []).map((q) => q.question + (q.options?.length ? " [" + q.options.map((o) => o.label).join(" / ") + "]" : "")),
          ].filter(Boolean).join("\n"),
        });
      actions.appendChild(asideBtn);
      actions.appendChild(dismissBtn);
      card.appendChild(actions);
      qContainers.forEach((fn) => fn());

      card.onsubmit = async (ev) => {
        ev.preventDefault();
        if (busy) return;
        const answers = questions.map((q) => {
          const sel = selections[q.id] || [];
          const txt = (otherText[q.id] || "").trim();
          const useOther = (q.options || []).length === 0 || !!otherActive[q.id] || txt.length > 0;
          return {
            question_id: q.id,
            selected: sel,
            other_text: useOther && txt.length > 0 ? txt : null,
          };
        });
        busy = true;
        submitBtn.textContent = "Submitting…";
        syncSubmitDisabled();
        try {
          const res = await fetch(
            state.baseUrl.replace(/\/$/, "") + `/v1/chat/questions/${encodeURIComponent(prompt.prompt_id)}/answer`,
            {
              method: "POST",
              headers: authHeaders(),
              body: JSON.stringify({ answers, destination: prompt.destination || "local_chat" }),
            }
          );
          const data = await res.json().catch(() => ({}));
          if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
          if (data.prompt) applyQuestionPromptUpdate(data.prompt);
        } catch (err) {
          busy = false;
          submitBtn.textContent = prompt.source === "builder_harness" ? "Send to builder" : "Submit answer";
          errEl.textContent = String(err.message || err);
          errEl.style.display = "block";
          syncSubmitDisabled();
        }
      };

      dismissBtn.onclick = async () => {
        if (busy) return;
        busy = true;
        dismissBtn.textContent = "Dismissing…";
        syncSubmitDisabled();
        try {
          const res = await fetch(
            state.baseUrl.replace(/\/$/, "") + `/v1/chat/questions/${encodeURIComponent(prompt.prompt_id)}/dismiss`,
            {
              method: "POST",
              headers: authHeaders(),
              body: JSON.stringify({ reason: "Dismissed from mobile web" }),
            }
          );
          const data = await res.json().catch(() => ({}));
          if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
          if (data.prompt) applyQuestionPromptUpdate(data.prompt);
        } catch (err) {
          busy = false;
          dismissBtn.textContent = "Dismiss";
          errEl.textContent = String(err.message || err);
          errEl.style.display = "block";
          syncSubmitDisabled();
        }
      };
    } else if (prompt.resolved_by) {
      const foot = document.createElement("div");
      foot.className = "qp-foot";
      foot.textContent = `Resolved by ${prompt.resolved_by}`;
      card.appendChild(foot);
    }

    return card;
  }

  function upsertEntry(entry) {
    // Reconcile optimistic send by idempotency_key or message_id
    if (entry.idempotency_key) {
      for (const [k, existing] of state.entries.entries()) {
        if (existing.idempotency_key === entry.idempotency_key && k !== entry.message_id) {
          state.entries.delete(k);
        }
      }
    }
    const key = entry.message_id || entry.localId;
    state.entries.set(key, entry);
  }

  function sortedEntries() {
    return Array.from(state.entries.values()).sort((a, b) => {
      const sa = a.seq > 0 ? a.seq : Number.MAX_SAFE_INTEGER;
      const sb = b.seq > 0 ? b.seq : Number.MAX_SAFE_INTEGER;
      if (sa !== sb) return sa - sb;
      return (a.createdMs || 0) - (b.createdMs || 0);
    });
  }

  function renderTimeline(stickToBottom) {
    const container = $("timeline");
    const wasNearBottom = stickToBottom || (container.scrollHeight - container.scrollTop - container.clientHeight < 110);
    const list = sortedEntries();
    $("load-older").classList.toggle("show", state.hasMore && list.length > 0);
    $("empty-state").style.display = list.length === 0 ? "block" : "none";

    // Rebuild message nodes cleanly while preserving load-older and empty-state
    Array.from(container.querySelectorAll(".msg-row")).forEach((n) => n.remove());

    for (const m of list) {
      const isUser = m.sender !== "assistant" && m.sender !== "system";
      const row = document.createElement("div");
      row.className = "msg-row " + (isUser ? "user" : "assistant");

      const bubble = document.createElement("div");
      bubble.className = "bubble" + (isUser ? "" : " md");
      if (isUser) {
        bubble.textContent = m.content;
      } else {
        const widgets = Array.isArray(m.widgets) ? m.widgets : [];
        bubble.innerHTML = renderMarkdown(m.content) + widgets.map(renderWidget).join("");
        for (const w of widgets) {
          if (w && w.widget === "question_prompt") {
            bubble.appendChild(renderQuestionPromptNode(w));
          } else if (w && w.widget === "goal_dispatch_notice") {
            bubble.appendChild(renderGoalDispatchNode(w));
          }
        }
      }
      row.appendChild(bubble);

      const meta = document.createElement("div");
      meta.className = "msg-meta";
      const timeStr = m.created_at ? new Date(m.created_at).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" }) : "";
      if (m.delivery === "sending") {
        meta.textContent = "Sending…";
      } else if (m.delivery === "failed") {
        meta.innerHTML = `<span>Failed</span>`;
        const retry = document.createElement("button");
        retry.className = "retry-btn";
        retry.type = "button";
        retry.textContent = "Retry";
        retry.onclick = () => sendOptimistic(m.content, m.localId, m.idempotency_key);
        meta.appendChild(retry);
      } else if (m.processingError) {
        meta.innerHTML = `<span style="color:#fca5a5;">Failed (${escapeHtml(m.failedStage || "processing")}): ${escapeHtml(m.processingError)}</span>`;
        if (m.actionableHint) {
          const hint = document.createElement("div");
          hint.style.cssText = "font-size:11px;color:var(--muted);margin-top:2px;";
          hint.textContent = m.actionableHint;
          meta.appendChild(hint);
        }
        if (m.retryable !== false) {
          const retry = document.createElement("button");
          retry.className = "retry-btn";
          retry.type = "button";
          retry.textContent = "Retry";
          retry.onclick = () => retryProcessing(m.message_id);
          meta.appendChild(retry);
        }
      } else {
        const badges = [timeStr];
        if (!isUser && m.project_id) badges.push(m.project_id);
        const qWidgets = (Array.isArray(m.widgets) ? m.widgets : []).filter((w) => w && w.widget === "question_prompt");
        const allQuestionsResolved = qWidgets.length > 0 && qWidgets.every((w) => w.status && w.status !== "pending");
        if (m.requires_reply && !allQuestionsResolved) badges.push("awaiting reply");
        const metaText = document.createElement("span");
        metaText.textContent = badges.filter(Boolean).join(" · ");
        meta.appendChild(metaText);
        if (m.message_id) {
          const asideBtn = document.createElement("button");
          asideBtn.type = "button";
          asideBtn.className = "msg-aside-link";
          asideBtn.textContent = "Aside";
          asideBtn.onclick = () => {
            const qp = qWidgets[0] || null;
            openMobileAside({
              kind: qp ? "question" : "message",
              message_id: m.message_id,
              prompt_id: qp ? qp.prompt_id : null,
              project_id: m.project_id || (qp ? qp.project_id : null) || null,
              title: (qp && qp.title) || (m.project_id ? `${m.project_id} update` : isUser ? "Your message" : "Anvil message"),
              excerpt: String(m.content || "").slice(0, 700),
            });
          };
          meta.appendChild(asideBtn);
        }
      }
      row.appendChild(meta);
      container.appendChild(row);
    }

    if (wasNearBottom) {
      container.scrollTop = container.scrollHeight;
    }
  }

  function renderPending() {
    const bar = $("pending-bar");
    bar.innerHTML = "";
    const inlineOpenIds = new Set();
    for (const entry of state.entries.values()) {
      for (const w of (entry.widgets || [])) {
        if (w && w.widget === "question_prompt" && w.status === "pending") {
          inlineOpenIds.add(w.prompt_id);
        }
      }
    }
    const waitingHandoffs = Array.from(state.handoffs.values()).filter(
      (s) => s && s.status === "waiting_for_user"
    );
    const isGenericBlockerQuestion = (q) => {
      const norm = String(q || "").trim().replace(/[?.!]+$/, "").toLowerCase();
      return (
        norm === "how would you like to proceed" ||
        norm === "what would you like to do" ||
        norm === "how should we proceed" ||
        norm === "how should i proceed" ||
        norm === "please confirm how to proceed"
      );
    };
    const isCoveredByHandoff = (p) => {
      if (p.kind !== "blocker" || p.question_prompt || (Array.isArray(p.choices) && p.choices.length > 0)) {
        return false;
      }
      const body = String(p.content || "");
      return waitingHandoffs.some(
        (h) =>
          (h.session_id && body.includes(h.session_id)) ||
          (h.project_id && p.project_id && String(h.project_id).toLowerCase() === String(p.project_id).toLowerCase())
      );
    };
    const open = state.pendingReplies.filter(
      (p) =>
        !p.resolved &&
        !(p.question_prompt && inlineOpenIds.has(p.question_prompt.prompt_id)) &&
        !isCoveredByHandoff(p)
    );
    bar.classList.toggle("show", open.length > 0);
    for (const p of open) {
      const card = document.createElement("div");
      card.className = "pending-card";
      const title = document.createElement("div");
      title.className = "pending-title";
      title.textContent = (p.project_id ? `[${p.project_id}] ` : "") + (p.title || p.kind || "Needs reply");
      card.appendChild(title);

      const q = document.createElement("div");
      q.className = "pending-q";
      const useContent =
        !p.question || (p.kind === "blocker" && isGenericBlockerQuestion(p.question));
      q.textContent = useContent ? (p.content || p.question || "") : p.question;
      card.appendChild(q);

      const row = document.createElement("div");
      row.className = "choice-row";
      if (Array.isArray(p.choices) && p.choices.length > 0) {
        for (const ch of p.choices) {
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "choice-btn";
          btn.textContent = ch;
          btn.onclick = () => replyPending(p.message_id, ch);
          row.appendChild(btn);
        }
      }
      const pAsideBtn = document.createElement("button");
      pAsideBtn.type = "button";
      pAsideBtn.className = "msg-aside-link";
      pAsideBtn.textContent = "Aside";
      pAsideBtn.onclick = () =>
        openMobileAside({
          kind: p.question_prompt ? "question" : "message",
          message_id: p.message_id,
          prompt_id: p.question_prompt ? p.question_prompt.prompt_id : null,
          project_id: p.project_id || null,
          title: p.title || "Pending question",
          excerpt: String(p.content || p.question || "").slice(0, 700),
        });
      row.appendChild(pAsideBtn);
      card.appendChild(row);
      bar.appendChild(card);
    }
  }

  function setActivity(activity) {
    const bar = $("activity-bar");
    const txt = $("activity-text");
    if (!activity || activity.state === "idle") {
      bar.classList.remove("show");
      return;
    }
    if (activity.state === "buffering") {
      txt.textContent = `Buffering burst (${activity.count || 1})…`;
    } else if (activity.state === "thinking") {
      txt.textContent = activity.summary ? `Thinking: ${activity.summary}` : "Thinking…";
    } else if (activity.state === "composing") {
      txt.textContent = "Composing reply…";
    } else {
      txt.textContent = "Working…";
    }
    bar.classList.add("show");
  }

  function renderHandoffs() {
    const bar = $("handoff-bar");
    if (!bar) return;
    const waiting = Array.from(state.handoffs.values()).filter((s) => s.status === "waiting_for_user");
    bar.classList.toggle("show", waiting.length > 0);
    bar.innerHTML = "";
    for (const s of waiting) {
      const card = document.createElement("div");
      card.className = "handoff-card";
      const projectPill = s.project_id
        ? `<span class="handoff-pill">${escapeHtml(s.project_id)}</span>`
        : "";
      card.innerHTML = `<div class="handoff-row"><strong>${escapeHtml(s.title)}</strong>${projectPill}<span class="handoff-pill">${escapeHtml(s.node_label)}</span><span class="handoff-pill">${escapeHtml(s.backend)}</span></div><div style="font-size:12px;color:var(--muted);">${escapeHtml(s.reason)}</div>`;
      const row = document.createElement("div");
      row.className = "handoff-row";
      const openBtn = document.createElement("button");
      openBtn.type = "button";
      openBtn.className = "handoff-btn";
      openBtn.textContent = s.interactive_stream ? "Open Live Browser" : "Open Handoff";
      openBtn.onclick = () => openHandoffModal(s.session_id);
      row.appendChild(openBtn);
      if (s.oauth_url) {
        const link = document.createElement("a");
        link.className = "handoff-btn ghost";
        link.href = s.oauth_url;
        link.target = "_blank";
        link.rel = "noreferrer";
        link.textContent = "OAuth URL ↗";
        row.appendChild(link);
      }
      const doneBtn = document.createElement("button");
      doneBtn.type = "button";
      doneBtn.className = "handoff-btn ghost";
      doneBtn.textContent = "Done";
      doneBtn.onclick = () => completeMobileHandoff(s.session_id);
      row.appendChild(doneBtn);
      card.appendChild(row);
      bar.appendChild(card);
    }
    renderPendingReplies();
  }

  async function apiPostJson(path, body) {
    const headers = { "Content-Type": "application/json" };
    if (state.token) headers["Authorization"] = `Bearer ${state.token}`;
    const res = await fetch(`${state.baseUrl.replace(/\/$/, "")}${path}`, {
      method: "POST",
      headers,
      body: JSON.stringify(body || {}),
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
    return data;
  }

  async function refreshMobileHandoffFrame() {
    if (!state.activeHandoffId) return;
    try {
      const payload = await apiGet(`/v1/browser/handoffs/${encodeURIComponent(state.activeHandoffId)}/frame`);
      const frame = payload.frame || payload;
      if (frame && frame.image_base64) {
        state.activeHandoffFrame = frame;
        const img = $("hm-img");
        img.src = `data:${frame.mime_type || "image/jpeg"};base64,${frame.image_base64}`;
        img.style.display = "block";
        $("hm-empty").style.display = "none";
        $("hm-status").textContent = `${frame.page_title || ""} ${frame.current_url || ""}`.trim();
      }
    } catch (err) {
      const msg = String(err.message || err);
      if (msg.includes("unknown browser handoff session")) {
        clearInterval(state.handoffTimer);
        state.handoffTimer = null;
        if (state.activeHandoffId) state.handoffs.delete(state.activeHandoffId);
        renderHandoffs();
        $("hm-status").textContent = "This browser handoff session expired (for example after a daemon restart). Start a fresh handoff to continue.";
      } else {
        $("hm-status").textContent = msg;
      }
    }
  }

  function openHandoffModal(sessionId) {
    const s = state.handoffs.get(sessionId);
    if (!s) return;
    state.activeHandoffId = sessionId;
    state.activeHandoffFrame = null;
    $("hm-title").textContent = `${s.title} (${s.node_label})`;
    $("hm-reason").textContent = s.reason || "";
    $("hm-img").style.display = "none";
    $("hm-empty").style.display = "block";
    $("hm-status").textContent = "";
    const oauthLink = $("hm-oauth-link");
    if (s.oauth_url) {
      oauthLink.href = s.oauth_url;
      oauthLink.style.display = "inline-block";
    } else {
      oauthLink.style.display = "none";
    }
    $("handoff-backdrop").classList.add("show");
    clearInterval(state.handoffTimer);
    if (s.interactive_stream) {
      refreshMobileHandoffFrame();
      state.handoffTimer = setInterval(refreshMobileHandoffFrame, 1800);
    } else {
      $("hm-empty").textContent = "Use OAuth link or paste callback URL below.";
    }
  }

  function closeHandoffModal() {
    clearInterval(state.handoffTimer);
    state.handoffTimer = null;
    state.activeHandoffId = null;
    $("handoff-backdrop").classList.remove("show");
  }

  async function sendMobileHandoffInput(input) {
    if (!state.activeHandoffId) return;
    try {
      const payload = await apiPostJson(`/v1/browser/handoffs/${encodeURIComponent(state.activeHandoffId)}/input`, input);
      const frame = payload.frame || payload;
      if (frame && frame.image_base64) {
        state.activeHandoffFrame = frame;
        const img = $("hm-img");
        img.src = `data:${frame.mime_type || "image/jpeg"};base64,${frame.image_base64}`;
        img.style.display = "block";
        $("hm-empty").style.display = "none";
      }
    } catch (err) {
      $("hm-status").textContent = String(err.message || err);
    }
  }

  async function completeMobileHandoff(sessionId) {
    try {
      const payload = await apiPostJson(`/v1/browser/handoffs/${encodeURIComponent(sessionId)}/complete`, {
        note: "Completed from Mobile PWA",
      });
      if (payload && payload.session_id) state.handoffs.set(payload.session_id, payload);
      renderHandoffs();
      if (state.activeHandoffId === sessionId) closeHandoffModal();
    } catch (err) {
      const msg = String(err.message || err);
      if (msg.includes("unknown browser handoff session")) {
        state.handoffs.delete(sessionId);
        renderHandoffs();
        if (state.activeHandoffId === sessionId) closeHandoffModal();
      } else {
        $("hm-status").textContent = msg;
      }
    }
  }

  function renderOpsStreams() {
    const bar = $("ops-stream-bar");
    if (!bar) return;
    const all = Array.from(state.opsRuns.values()).filter(
      (r) => r.status === "running" || (r.updatedMs || 0) > state.opsDismissedBeforeMs
    );
    bar.classList.toggle("show", all.length > 0);
    if (all.length === 0) {
      bar.innerHTML = "";
      return;
    }
    const recent = all.slice(-4);
    const activeCount = recent.filter((r) => r.status === "running").length;
    bar.innerHTML = "";

    const head = document.createElement("div");
    head.className = "ops-bar-head";
    head.innerHTML = `<span>${activeCount > 0 ? `Live Ops Code Stream (${activeCount} running)` : `Recent Ops Output (${recent.length})`}</span>`;
    const actions = document.createElement("div");
    actions.className = "ops-bar-actions";
    if (activeCount === 0) {
      const hide = document.createElement("button");
      hide.type = "button";
      hide.className = "ops-mini-btn";
      hide.textContent = "Hide";
      hide.onclick = () => { state.opsDismissedBeforeMs = Date.now(); renderOpsStreams(); };
      actions.appendChild(hide);
    }
    head.appendChild(actions);
    bar.appendChild(head);

    for (const r of recent) {
      const card = document.createElement("div");
      card.className = `ops-run-card ${r.status}`;

      const rhead = document.createElement("div");
      rhead.className = "ops-run-head";
      const statusText = r.status === "running"
        ? "LIVE"
        : r.status === "ok"
          ? `exit 0${r.durationMs != null ? ` · ${r.durationMs}ms` : ""}`
          : r.status === "cancelled"
            ? "CANCELLED"
            : r.status === "timed_out"
              ? "TIMEOUT"
              : `exit ${r.exitCode ?? -1}`;
      rhead.innerHTML = `<div class="ops-run-meta"><span class="ops-run-node">${escapeHtml(r.nodeLabel)}</span><span class="ops-run-lang">${escapeHtml(r.language)}</span><span class="ops-run-status ${escapeHtml(r.status)}">${escapeHtml(statusText)}</span></div>`;
      if (r.status === "running") {
        const stop = document.createElement("button");
        stop.type = "button";
        stop.className = "ops-stop-btn";
        stop.textContent = "Stop";
        stop.onclick = () => { apiRpc({ op: "cancel_ops_code", exec_id: r.execId }).catch(() => {}); };
        rhead.appendChild(stop);
      }
      card.appendChild(rhead);

      const fullCmd = (r.code && r.code.trim()) ? r.code : (r.codePreview || "");
      const singleCmd = r.codePreview || (fullCmd.split(/\r?\n/)[0] || "");
      if (fullCmd) {
        const isExpanded = state.opsExpandedCmdKeys.has(r.key);
        const wrap = document.createElement("div");
        wrap.className = "ops-run-preview-wrap";
        const barRow = document.createElement("div");
        barRow.className = "ops-run-preview-bar";

        const prev = document.createElement("button");
        prev.type = "button";
        prev.className = "ops-run-preview";
        prev.textContent = isExpanded ? "$ Full command" : ("$ " + singleCmd);
        prev.onclick = () => {
          if (state.opsExpandedCmdKeys.has(r.key)) state.opsExpandedCmdKeys.delete(r.key);
          else state.opsExpandedCmdKeys.add(r.key);
          renderOpsStreams();
        };
        barRow.appendChild(prev);

        const acts = document.createElement("div");
        acts.className = "ops-run-preview-actions";
        const toggleBtn = document.createElement("button");
        toggleBtn.type = "button";
        toggleBtn.className = "ops-run-preview-btn";
        toggleBtn.textContent = isExpanded ? "Hide ▴" : "Full ▾";
        toggleBtn.onclick = prev.onclick;
        acts.appendChild(toggleBtn);

        const copyBtn = document.createElement("button");
        copyBtn.type = "button";
        copyBtn.className = "ops-run-preview-btn";
        copyBtn.textContent = "Copy";
        copyBtn.onclick = () => {
          if (navigator.clipboard && navigator.clipboard.writeText) {
            navigator.clipboard.writeText(fullCmd).then(() => {
              copyBtn.textContent = "Copied";
              setTimeout(() => { copyBtn.textContent = "Copy"; }, 1400);
            }).catch(() => {});
          }
        };
        acts.appendChild(copyBtn);
        barRow.appendChild(acts);
        wrap.appendChild(barRow);

        if (isExpanded) {
          const fullPre = document.createElement("pre");
          fullPre.className = "ops-run-preview-full";
          fullPre.textContent = fullCmd;
          wrap.appendChild(fullPre);
        }
        card.appendChild(wrap);
      }

      const out = document.createElement("pre");
      out.className = "ops-run-out";
      if (!r.chunks.length && !r.error) {
        out.textContent = r.status === "running" ? "Streaming output…" : "(no output)";
      } else {
        for (const ch of r.chunks) {
          const sp = document.createElement("span");
          if (ch.stream === "stderr") sp.className = "ops-run-err";
          sp.textContent = ch.data;
          out.appendChild(sp);
        }
        if (r.error) {
          const errSp = document.createElement("span");
          errSp.className = "ops-run-err";
          errSp.textContent = "\n[error] " + r.error;
          out.appendChild(errSp);
        }
      }
      card.appendChild(out);
      bar.appendChild(card);
      out.scrollTop = out.scrollHeight;
    }
    bar.scrollTop = bar.scrollHeight;
  }

  function handleEnvelope(env) {
    if (!env || !env.event) return;
    if (env.cursor && env.cursor.seq > state.headCursor.seq) {
      state.headCursor = env.cursor;
      renderTopology();
    }
    const ev = env.event;
    if (ev.event === "user_message_accepted") {
      upsertEntry({
        seq: env.cursor.seq,
        message_id: ev.message_id,
        idempotency_key: ev.idempotency_key || null,
        sender: ev.sender || "user",
        content: ev.content,
        widgets: [],
        requires_reply: false,
        created_at: env.timestamp,
        createdMs: Date.parse(env.timestamp) || Date.now(),
        delivery: "sent",
      });
      renderTimeline(true);
    } else if (ev.event === "outbound_delivered") {
      upsertEntry({
        seq: env.cursor.seq,
        message_id: ev.message_id,
        sender: "assistant",
        project_id: ev.project_id || null,
        content: ev.content,
        widgets: ev.widgets || [],
        requires_reply: !!ev.requires_reply,
        created_at: env.timestamp,
        createdMs: Date.parse(env.timestamp) || Date.now(),
        delivery: "sent",
      });
      setActivity({ state: "idle" });
      renderTimeline(true);
      if (ev.requires_reply) refreshPending();
    } else if (ev.event === "chat_activity_changed") {
      setActivity(ev.activity);
    } else if (ev.event === "message_processing_failed") {
      setActivity({ state: "idle" });
      const ids = Array.isArray(ev.message_ids) ? ev.message_ids : [];
      for (const mid of ids) {
        const entry = state.entries.get(mid);
        if (entry) {
          entry.processingError = ev.error || "Processing failed";
          entry.failedStage = ev.stage || "categorization";
          entry.actionableHint = ev.actionable_hint || "";
          entry.retryable = ev.retryable !== false;
        }
      }
      renderTimeline(false);
    } else if (ev.event === "message_processing_retrying") {
      const entry = state.entries.get(ev.message_id);
      if (entry) {
        entry.processingError = null;
        entry.failedStage = null;
        entry.actionableHint = null;
      }
      setActivity({ state: "buffering", count: 1 });
      renderTimeline(false);
    } else if (ev.event === "pending_reply_resolved") {
      state.pendingReplies = state.pendingReplies.filter((p) => p.message_id !== ev.message_id);
      renderPending();
    } else if (ev.event === "question_prompt_updated") {
      if (ev.prompt) applyQuestionPromptUpdate(ev.prompt);
    } else if (ev.event === "goal_dispatch_updated" && ev.dispatch && ev.dispatch.id) {
      state.goalDispatches.set(ev.dispatch.id, ev.dispatch);
      renderTimeline(false);
    } else if (ev.event === "runtime_state_loaded") {
      const inp = $("msg-input");
      if (inp) state.draftsByProfile.set(state.activeProfileId, inp.value || "");
      const nextProfile = ev.active_profile_id || "main";
      state.activeProfileId = nextProfile;
      if (inp) inp.value = state.draftsByProfile.get(nextProfile) || "";
      state.entries.clear();
      state.opsRuns.clear();
      state.opsExpandedCmdKeys.clear();
      state.handoffs.clear();
      state.goalDispatches.clear();
      state.pendingReplies = [];
      state.headCursor = { term: 0, seq: 0 };
      state.oldestSeq = null;
      state.hasMore = false;
      setActivity({ state: "idle" });
      closeHandoffModal();
      hydrateAndConnect();
    } else if (ev.event === "ops_code_started") {
      const key = `${ev.exec_id}:${ev.target_node_id}`;
      state.opsRuns.set(key, {
        key,
        execId: ev.exec_id,
        nodeId: ev.target_node_id,
        nodeLabel: ev.target_node_label || ev.target_node_id,
        language: ev.language || "python",
        codePreview: ev.code_preview || "",
        code: ev.code || "",
        status: "running",
        exitCode: null,
        durationMs: null,
        error: null,
        chunks: [],
        updatedMs: Date.now(),
      });
      if (state.opsRuns.size > 16) {
        const oldestKey = state.opsRuns.keys().next().value;
        if (oldestKey) state.opsRuns.delete(oldestKey);
      }
      renderOpsStreams();
    } else if (ev.event === "ops_code_chunk") {
      const key = `${ev.exec_id}:${ev.target_node_id}`;
      let run = state.opsRuns.get(key);
      if (!run) {
        run = {
          key,
          execId: ev.exec_id,
          nodeId: ev.target_node_id,
          nodeLabel: ev.target_node_label || ev.target_node_id,
          language: "python",
          codePreview: "",
          status: "running",
          exitCode: null,
          durationMs: null,
          error: null,
          chunks: [],
          updatedMs: Date.now(),
        };
        state.opsRuns.set(key, run);
      }
      if (run.chunks.length < 300) {
        run.chunks.push({ stream: ev.stream || "stdout", data: ev.data || "" });
      }
      run.updatedMs = Date.now();
      renderOpsStreams();
    } else if (ev.event === "ops_code_finished") {
      const key = `${ev.exec_id}:${ev.target_node_id}`;
      let run = state.opsRuns.get(key);
      if (!run) {
        run = {
          key,
          execId: ev.exec_id,
          nodeId: ev.target_node_id,
          nodeLabel: ev.target_node_label || ev.target_node_id,
          language: ev.language || "python",
          codePreview: "",
          status: "ok",
          exitCode: null,
          durationMs: null,
          error: null,
          chunks: [],
          updatedMs: Date.now(),
        };
        state.opsRuns.set(key, run);
      }
      run.status = ev.cancelled ? "cancelled" : ev.timed_out ? "timed_out" : ev.ok ? "ok" : "failed";
      run.exitCode = ev.exit_code;
      run.durationMs = ev.duration_ms;
      run.error = ev.error || null;
      if (!run.chunks.length && ev.output_excerpt) {
        run.chunks.push({ stream: ev.ok ? "stdout" : "stderr", data: ev.output_excerpt + "\n" });
      }
      run.updatedMs = Date.now();
      renderOpsStreams();
    } else if (ev.event === "browser_handoff_updated" && ev.session) {
      state.handoffs.set(ev.session.session_id, ev.session);
      renderHandoffs();
    } else if (ev.event === "peer_status_changed" || ev.event === "leadership_changed") {
      apiGet("/v1/cluster").then((c) => { state.cluster = c; renderTopology(); }).catch(() => {});
    } else if (ev.event === "runtime_reset") {
      state.entries.clear();
      state.opsRuns.clear();
      state.opsExpandedCmdKeys.clear();
      state.handoffs.clear();
      state.goalDispatches.clear();
      closeHandoffModal();
      state.pendingReplies = [];
      state.headCursor = { term: 0, seq: 0 };
      state.oldestSeq = null;
      state.hasMore = false;
      renderHandoffs();
      renderOpsStreams();
      renderPending();
      renderTimeline(true);
    }
  }

  async function retryProcessing(messageId) {
    const entry = state.entries.get(messageId);
    if (entry) {
      entry.processingError = null;
      entry.failedStage = null;
      entry.actionableHint = null;
    }
    setActivity({ state: "buffering", count: 1 });
    renderTimeline(false);
    try {
      await apiRpc({
        op: "retry_message_processing",
        message_id: messageId,
        destination: DEST,
      });
    } catch (err) {
      setActivity({ state: "idle" });
      if (entry) {
        entry.processingError = String(err.message || err);
        entry.failedStage = "categorization";
        entry.retryable = true;
      }
      renderTimeline(false);
    }
  }

  async function refreshPending() {
    try {
      const data = await apiGet(`/v1/chat/pending?destination=${encodeURIComponent(DEST)}`);
      state.pendingReplies = data.items || [];
      renderPending();
    } catch {}
  }

  async function hydrateAndConnect() {
    clearTimeout(state.reconnectTimer);
    if (state.ws) { try { state.ws.close(); } catch {} state.ws = null; }
    setView("chat");
    setPhase("connecting");

    try {
      const [health, cluster, page, pending, handoffsResp, goalsResp] = await Promise.all([
        apiGet("/v1/health"),
        apiGet("/v1/cluster"),
        apiGet(`/v1/chat/timeline?destination=${encodeURIComponent(DEST)}&limit=50`),
        apiGet(`/v1/chat/pending?destination=${encodeURIComponent(DEST)}`),
        apiGet("/v1/browser/handoffs").catch(() => ({ sessions: [] })),
        apiGet("/v1/goals").catch(() => ({ dispatches: [] })),
      ]);
      state.health = health;
      state.cluster = cluster;
      if (health && health.active_profile_id) {
        const inp = $("msg-input");
        if (inp && health.active_profile_id !== state.activeProfileId) {
          state.draftsByProfile.set(state.activeProfileId, inp.value || "");
          state.activeProfileId = health.active_profile_id;
          inp.value = state.draftsByProfile.get(state.activeProfileId) || "";
        } else {
          state.activeProfileId = health.active_profile_id;
        }
      }
      state.headCursor = page.head_cursor || health.head_cursor || { term: 0, seq: 0 };
      state.hasMore = !!page.has_more;
      state.oldestSeq = page.oldest_seq || null;
      state.entries.clear();
      for (const e of page.entries || []) {
        upsertEntry({ ...e, createdMs: Date.parse(e.created_at) || 0, delivery: "sent" });
      }
      state.handoffs.clear();
      for (const s of handoffsResp.sessions || []) {
        state.handoffs.set(s.session_id, s);
      }
      state.goalDispatches.clear();
      for (const d of goalsResp.dispatches || []) {
        if (d && d.id) state.goalDispatches.set(d.id, d);
      }
      state.pendingReplies = pending.items || [];
      renderTopology();
      renderHandoffs();
      renderPending();
      renderTimeline(true);
      $("aside-btn").style.display = "inline-flex";
      loadMobileAsides();
      openWebSocket();
    } catch (err) {
      if (String(err.message) === "UNAUTHORIZED") {
        setPhase("disconnected");
        showError("Saved token was rejected (401). Please pair again.");
        setView("pair");
        return;
      }
      setPhase("reconnecting");
      scheduleReconnect();
    }
  }

  function openWebSocket() {
    const wsBase = state.baseUrl.replace(/\/$/, "").replace(/^https:/, "wss:").replace(/^http:/, "ws:");
    const wsUrl = state.token
      ? `${wsBase}/v1/ws?token=${encodeURIComponent(state.token)}`
      : `${wsBase}/v1/ws`;
    const ws = new WebSocket(wsUrl);
    state.ws = ws;

    ws.onopen = () => {
      state.reconnectDelay = 1000;
      ws.send(JSON.stringify({
        request_id: "hello-1",
        op: "hello",
        protocol_version: 1,
        client: { client_id: "pwa-" + uuid().slice(0, 8), surface: "mobile", label: state.deviceLabel },
        ...(state.token ? { token: state.token } : {}),
      }));
    };

    ws.onmessage = (ev) => {
      let frame;
      try { frame = JSON.parse(ev.data); } catch { return; }
      if (frame.frame === "hello_ack") {
        setPhase("connected");
        ws.send(JSON.stringify({
          request_id: "sub-1",
          op: "subscribe",
          topics: ["chat", "cluster", "projects"],
          since: state.headCursor,
          destination: DEST,
        }));
      } else if (frame.frame === "event") {
        handleEnvelope(frame.envelope);
      } else if (frame.frame === "replay_progress") {
        setActivity({
          state: "thinking",
          summary: `Syncing events (${frame.replayed_count || 0}/${frame.total_to_replay || "?"})…`,
        });
      } else if (frame.frame === "replay_complete" && frame.head_cursor) {
        if (frame.complete !== false && frame.head_cursor.seq > state.headCursor.seq) {
          state.headCursor = frame.head_cursor;
        }
        setActivity({ state: "idle" });
        renderTopology();
      } else if (frame.frame === "response" && frame.ok === false && frame.error?.code === "unauthorized") {
        setPhase("disconnected");
        showError("Device token revoked or unauthorized.");
        setView("pair");
      }
    };

    ws.onclose = () => {
      if (state.ws !== ws) return;
      state.ws = null;
      if (state.token || state.localOpenAuth) {
        setPhase("reconnecting");
        scheduleReconnect();
      }
    };
    ws.onerror = () => { try { ws.close(); } catch {} };
  }

  function scheduleReconnect() {
    clearTimeout(state.reconnectTimer);
    const delay = state.reconnectDelay;
    state.reconnectDelay = Math.min(delay * 1.7, 15000);
    state.reconnectTimer = setTimeout(() => {
      if (state.token || state.localOpenAuth) hydrateAndConnect();
    }, delay);
  }

  async function sendOptimistic(content, existingLocalId, existingIdem, replyContext) {
    const trimmed = content.trim();
    if (!trimmed) return;
    const localId = existingLocalId || ("local-" + uuid().slice(0, 10));
    const idem = existingIdem || ("mob-" + uuid());
    upsertEntry({
      seq: 0,
      localId,
      message_id: localId,
      idempotency_key: idem,
      sender: "user",
      content: trimmed,
      widgets: [],
      requires_reply: false,
      reply_context: replyContext || null,
      created_at: new Date().toISOString(),
      createdMs: Date.now(),
      delivery: "sending",
    });
    renderTimeline(true);

    try {
      const resp = await apiRpc({
        op: "send_message",
        content: trimmed,
        destination: DEST,
        source_surface: "mobile",
        ...(state.targetWorker ? { target_worker: state.targetWorker } : {}),
        ...(replyContext ? { reply_context: replyContext } : {}),
      }, idem);
      if (resp.ok && resp.payload?.kind === "message_accepted") {
        state.entries.delete(localId);
        upsertEntry({
          seq: resp.payload.cursor?.seq || 0,
          message_id: resp.payload.message_id,
          idempotency_key: idem,
          sender: "user",
          content: trimmed,
          widgets: [],
          requires_reply: false,
          reply_context: replyContext || null,
          created_at: new Date().toISOString(),
          createdMs: Date.now(),
          delivery: "sent",
        });
        renderTimeline(true);
      } else {
        throw new Error(resp.error?.message || "send rejected");
      }
    } catch {
      const cur = state.entries.get(localId);
      if (cur) { cur.delivery = "failed"; renderTimeline(false); }
    }
  }

  async function replyPending(pendingMessageId, choiceText) {
    const pending = state.pendingReplies.find((p) => p.message_id === pendingMessageId);
    const replyContext = {
      reply_to_message_id: pendingMessageId,
      ...(pending?.project_id ? { project_id: pending.project_id } : {}),
      ...(pending?.title ? { question_title: pending.title } : {}),
      ...(pending?.question || pending?.content
        ? { question_preview: String(pending.question || pending.content).slice(0, 180) }
        : {}),
    };
    await sendOptimistic(choiceText, null, null, replyContext);
    try {
      await apiRpc({ op: "resolve_pending_reply", message_id: pendingMessageId });
      state.pendingReplies = state.pendingReplies.filter((p) => p.message_id !== pendingMessageId);
      renderPending();
    } catch {}
  }

  // Event bindings
  $("pair-btn").onclick = async () => {
    showError("");
    const baseUrl = $("input-url").value.trim().replace(/\/$/, "");
    const code = $("input-code").value.trim().toUpperCase();
    const label = $("input-label").value.trim() || "iPhone";
    if (!baseUrl || !code) { showError("Enter both Daemon URL and Pairing Code."); return; }
    $("pair-btn").disabled = true;
    try {
      const res = await fetch(baseUrl + "/v1/pair/claim", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ code, label, surface: "mobile" }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok || !data.token) {
        throw new Error(data.error || `Pairing failed (HTTP ${res.status})`);
      }
      state.baseUrl = baseUrl;
      state.token = data.token;
      state.deviceLabel = data.device?.label || label;
      saveCreds();
      await hydrateAndConnect();
    } catch (err) {
      showError(err.message || "Could not reach daemon");
    } finally {
      $("pair-btn").disabled = false;
    }
  };

  $("token-btn").onclick = async () => {
    showError("");
    const baseUrl = $("input-url").value.trim().replace(/\/$/, "");
    const tok = $("input-token").value.trim();
    const label = $("input-label").value.trim() || "iPhone";
    if (!baseUrl || !tok) { showError("Enter both Daemon URL and Bearer Token."); return; }
    state.baseUrl = baseUrl;
    state.token = tok;
    state.deviceLabel = label;
    saveCreds();
    await hydrateAndConnect();
  };

  $("composer").onsubmit = (e) => {
    e.preventDefault();
    const input = $("msg-input");
    const text = input.value;
    if (!text.trim()) return;
    input.value = "";
    input.style.height = "auto";
    sendOptimistic(text);
  };

  $("msg-input").addEventListener("input", (e) => {
    const el = e.target;
    el.style.height = "auto";
    el.style.height = Math.min(el.scrollHeight, 130) + "px";
  });

  $("load-older").onclick = async () => {
    if (state.loadingOlder || !state.oldestSeq) return;
    state.loadingOlder = true;
    $("load-older").textContent = "Loading…";
    try {
      const page = await apiGet(`/v1/chat/timeline?destination=${encodeURIComponent(DEST)}&before_seq=${state.oldestSeq}&limit=50`);
      state.hasMore = !!page.has_more;
      if (page.oldest_seq) state.oldestSeq = page.oldest_seq;
      for (const e of page.entries || []) {
        upsertEntry({ ...e, createdMs: Date.parse(e.created_at) || 0, delivery: "sent" });
      }
      renderTimeline(false);
    } finally {
      state.loadingOlder = false;
      $("load-older").textContent = "Load earlier messages";
    }
  };

  $("hm-hide").onclick = () => closeHandoffModal();
  $("handoff-backdrop").onclick = (e) => { if (e.target === $("handoff-backdrop")) closeHandoffModal(); };
  $("hm-snap").onclick = () => refreshMobileHandoffFrame();
  $("hm-img").onclick = (e) => {
    const img = $("hm-img");
    const frame = state.activeHandoffFrame;
    if (!img || !frame) return;
    const rect = img.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    const x = Math.round(((e.clientX - rect.left) / rect.width) * (frame.width || 1280));
    const y = Math.round(((e.clientY - rect.top) / rect.height) * (frame.height || 800));
    sendMobileHandoffInput({ action: "click", x, y });
  };
  $("hm-type").onclick = () => {
    const el = $("hm-text");
    if (!el || !el.value) return;
    const text = el.value;
    el.value = "";
    sendMobileHandoffInput({ action: "type_text", text });
  };
  $("hm-enter").onclick = () => sendMobileHandoffInput({ action: "key_press", key: "Enter" });
  $("hm-relay").onclick = async () => {
    const el = $("hm-oauth");
    if (!el || !el.value.trim() || !state.activeHandoffId) return;
    try {
      const res = await apiPostJson(`/v1/browser/handoffs/${encodeURIComponent(state.activeHandoffId)}/relay-oauth`, {
        callback_url: el.value.trim(),
      });
      $("hm-status").textContent = res.message || "OAuth callback relayed";
      el.value = "";
    } catch (err) {
      const msg = String(err.message || err);
      if (msg.includes("unknown browser handoff session")) {
        clearInterval(state.handoffTimer);
        state.handoffTimer = null;
        if (state.activeHandoffId) state.handoffs.delete(state.activeHandoffId);
        renderHandoffs();
        $("hm-status").textContent = "This browser handoff session expired (for example after a daemon restart). Start a fresh handoff to continue.";
      } else {
        $("hm-status").textContent = msg;
      }
    }
  };
  $("hm-done").onclick = () => { if (state.activeHandoffId) completeMobileHandoff(state.activeHandoffId); };

  $("settings-btn").onclick = () => { renderTopology(); $("sheet-backdrop").classList.add("show"); };

  async function callMobileRpc(op, fields) {
    const payload = await apiRpc({ op, ...(fields || {}) });
    if (payload && payload.ok === false) {
      throw new Error((payload.error && payload.error.message) || `RPC ${op} failed`);
    }
    return (payload && payload.payload && payload.payload.value) || (payload && payload.payload) || payload;
  }

  function updateAsideHeaderBadge() {
    const badge = $("aside-count-badge");
    if (!badge) return;
    const n = state.asideThreads.length;
    badge.textContent = String(n);
    badge.style.display = n > 0 ? "inline-block" : "none";
  }

  async function loadMobileAsides() {
    try {
      const data = await callMobileRpc("list_chat_asides", { destination: DEST, limit: 40 });
      state.asideThreads = Array.isArray(data?.threads) ? data.threads : [];
      if (state.activeAsideThreadId && !state.asideThreads.some((t) => t.thread_id === state.activeAsideThreadId)) {
        state.activeAsideThreadId = state.asideThreads[0]?.thread_id || null;
      }
      updateAsideHeaderBadge();
      if ($("aside-backdrop").classList.contains("show")) renderMobileAside();
    } catch {}
  }

  function openMobileAside(anchor) {
    const nextAnchor = anchor || { kind: "chat" };
    state.asideAnchor = nextAnchor;
    const matched = state.asideThreads.find((t) => {
      if (nextAnchor.prompt_id && t.anchor?.prompt_id === nextAnchor.prompt_id) return true;
      if (nextAnchor.entry_id && t.anchor?.entry_id === nextAnchor.entry_id) return true;
      if (nextAnchor.message_id && t.anchor?.message_id === nextAnchor.message_id) return true;
      return false;
    });
    if (matched) {
      state.activeAsideThreadId = matched.thread_id;
    } else if (nextAnchor.kind !== "chat") {
      state.activeAsideThreadId = null;
    } else if (!state.activeAsideThreadId && state.asideThreads.length > 0) {
      state.activeAsideThreadId = state.asideThreads[0].thread_id;
    }
    $("aside-error").style.display = "none";
    $("aside-backdrop").classList.add("show");
    renderMobileAside();
    setTimeout(() => { try { $("aside-input").focus(); } catch {} }, 60);
  }

  function renderMobileAside() {
    const thread = state.asideThreads.find((t) => t.thread_id === state.activeAsideThreadId) || null;
    const effAnchor = (thread && thread.anchor) || state.asideAnchor || { kind: "chat" };
    $("aside-clear-btn").style.display = thread ? "inline-block" : "none";

    const bar = $("aside-thread-bar");
    const sel = $("aside-thread-select");
    if (state.asideThreads.length > 0) {
      bar.style.display = "block";
      sel.innerHTML = "";
      const newOpt = document.createElement("option");
      newOpt.value = "";
      newOpt.textContent = effAnchor.kind !== "chat" && !thread
        ? `New Aside · ${effAnchor.title || effAnchor.project_id || effAnchor.kind}`
        : "New General Chat Aside";
      sel.appendChild(newOpt);
      for (const t of state.asideThreads) {
        const opt = document.createElement("option");
        opt.value = t.thread_id;
        const lbl = (t.anchor?.title || t.anchor?.project_id || "General Chat Aside").slice(0, 44);
        opt.textContent = `${lbl} (${(t.turns || []).length})`;
        sel.appendChild(opt);
      }
      sel.value = thread ? thread.thread_id : "";
    } else {
      bar.style.display = "none";
    }

    const anchorBox = $("aside-anchor-box");
    if (effAnchor && effAnchor.kind && effAnchor.kind !== "chat") {
      anchorBox.style.display = "block";
      const head = `<strong>${escapeHtml(String(effAnchor.kind).toUpperCase())}</strong>`
        + (effAnchor.project_id ? ` · <code>${escapeHtml(effAnchor.project_id)}</code>` : "")
        + (effAnchor.title ? ` · ${escapeHtml(effAnchor.title)}` : "");
      const exc = effAnchor.excerpt
        ? `<div class="aside-anchor-excerpt">${escapeHtml(effAnchor.excerpt)}</div>`
        : "";
      anchorBox.innerHTML = head + exc;
    } else {
      anchorBox.style.display = "none";
    }

    const body = $("aside-body");
    body.innerHTML = "";
    const turns = (thread && Array.isArray(thread.turns)) ? thread.turns : [];
    if (turns.length === 0 && !state.asideBusy) {
      const intro = document.createElement("div");
      intro.style.cssText = "font-size:13px;color:var(--muted);line-height:1.45;";
      intro.textContent = "Ask anything about this chat, a card, quotas, conflicts, or how Anvil's code works. I inspect live cluster state, git, and source files read-only without touching main chat.";
      body.appendChild(intro);
      const starters = effAnchor.kind === "question"
        ? [
            "What is this actually asking and why?",
            "Check live quotas & code — is this recommendation right?",
            "What happens if I unlock it with an xhigh coding floor?",
          ]
        : [
            "Explain what's happening here from live state & code",
            "Check live quotas, active runs, and any inbox blockers",
            "What's the cleanest reply to send in main chat?",
          ];
      const list = document.createElement("div");
      list.className = "aside-starters";
      for (const s of starters) {
        const b = document.createElement("button");
        b.type = "button";
        b.className = "aside-starter";
        b.textContent = s;
        b.onclick = () => sendMobileAside(s);
        list.appendChild(b);
      }
      body.appendChild(list);
    } else {
      for (const t of turns) {
        const el = document.createElement("div");
        el.className = "aside-turn " + (t.role === "user" ? "user" : "assistant");
        const meta = document.createElement("div");
        meta.className = "aside-turn-meta";
        const who = document.createElement("span");
        who.className = "aside-turn-author";
        who.textContent = t.role === "user" ? "You" : "Aside Advisor";
        meta.appendChild(who);
        if (t.model) {
          const mSpan = document.createElement("span");
          mSpan.textContent = t.model;
          meta.appendChild(mSpan);
        }
        if (t.duration_ms > 0) {
          const dSpan = document.createElement("span");
          dSpan.textContent = (t.duration_ms / 1000).toFixed(1) + "s";
          meta.appendChild(dSpan);
        }
        el.appendChild(meta);

        const content = document.createElement("div");
        if (t.role === "assistant") {
          content.className = "md";
          content.innerHTML = renderMarkdown(t.content || "");
        } else {
          content.textContent = t.content || "";
        }
        el.appendChild(content);

        if (t.role === "assistant") {
          if (Array.isArray(t.inspected_sources) && t.inspected_sources.length > 0) {
            const srcs = document.createElement("div");
            srcs.className = "aside-sources";
            for (const src of t.inspected_sources.slice(0, 6)) {
              const pill = document.createElement("span");
              pill.className = "aside-src-pill";
              pill.textContent = src;
              srcs.appendChild(pill);
            }
            el.appendChild(srcs);
          }
          const useBtn = document.createElement("button");
          useBtn.type = "button";
          useBtn.className = "aside-use-btn";
          useBtn.textContent = "Use in Main Chat";
          useBtn.onclick = () => {
            const inp = $("msg-input");
            inp.value = inp.value.trim() ? `${inp.value}\n\n${t.content}` : t.content;
            inp.dispatchEvent(new Event("input"));
            $("aside-backdrop").classList.remove("show");
            inp.focus();
          };
          el.appendChild(useBtn);
        }
        body.appendChild(el);
      }
      if (state.asideBusy) {
        const wait = document.createElement("div");
        wait.className = "aside-turn assistant";
        wait.innerHTML = `<div class="aside-turn-meta"><span class="aside-turn-author">Aside Advisor</span></div><div style="color:var(--muted);font-style:italic;">Inspecting live cluster state &amp; codebase…</div>`;
        body.appendChild(wait);
      }
    }
    body.scrollTop = body.scrollHeight;
  }

  async function sendMobileAside(rawText) {
    const inp = $("aside-input");
    const text = String(rawText != null ? rawText : inp.value).trim();
    if (!text || state.asideBusy) return;
    if (rawText == null) {
      inp.value = "";
      inp.style.height = "auto";
    }
    state.asideBusy = true;
    $("aside-send").disabled = true;
    $("aside-error").style.display = "none";
    renderMobileAside();
    try {
      const thread = state.asideThreads.find((t) => t.thread_id === state.activeAsideThreadId) || null;
      const data = await callMobileRpc("send_chat_aside", {
        destination: DEST,
        thread_id: thread ? thread.thread_id : null,
        anchor: (thread && thread.anchor) || state.asideAnchor || { kind: "chat" },
        message: text,
      });
      const updated = data && data.thread ? data.thread : data;
      if (updated && updated.thread_id) {
        state.asideThreads = [
          updated,
          ...state.asideThreads.filter((t) => t.thread_id !== updated.thread_id),
        ];
        state.activeAsideThreadId = updated.thread_id;
        updateAsideHeaderBadge();
      }
    } catch (err) {
      const errEl = $("aside-error");
      errEl.textContent = String(err.message || err);
      errEl.style.display = "block";
      if (rawText == null) inp.value = text;
    } finally {
      state.asideBusy = false;
      $("aside-send").disabled = false;
      renderMobileAside();
    }
  }

  $("aside-btn").onclick = () => openMobileAside({ kind: "chat" });
  $("aside-close-btn").onclick = () => $("aside-backdrop").classList.remove("show");
  $("aside-backdrop").onclick = (e) => { if (e.target === $("aside-backdrop")) $("aside-backdrop").classList.remove("show"); };
  $("aside-new-btn").onclick = () => {
    state.activeAsideThreadId = null;
    state.asideAnchor = { kind: "chat" };
    renderMobileAside();
  };
  $("aside-clear-btn").onclick = async () => {
    if (!state.activeAsideThreadId || state.asideBusy) return;
    const tid = state.activeAsideThreadId;
    try {
      await callMobileRpc("clear_chat_aside", { thread_id: tid });
      state.asideThreads = state.asideThreads.filter((t) => t.thread_id !== tid);
      state.activeAsideThreadId = state.asideThreads[0]?.thread_id || null;
      updateAsideHeaderBadge();
      renderMobileAside();
    } catch (err) {
      $("aside-error").textContent = String(err.message || err);
      $("aside-error").style.display = "block";
    }
  };
  $("aside-thread-select").onchange = (e) => {
    const id = e.target.value || null;
    state.activeAsideThreadId = id;
    const found = state.asideThreads.find((t) => t.thread_id === id);
    if (found && found.anchor) state.asideAnchor = found.anchor;
    renderMobileAside();
  };
  $("aside-composer").onsubmit = (e) => { e.preventDefault(); sendMobileAside(); };
  $("aside-input").addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      sendMobileAside();
    }
  });
  $("close-sheet").onclick = () => $("sheet-backdrop").classList.remove("show");
  $("sheet-backdrop").onclick = (e) => { if (e.target === $("sheet-backdrop")) $("sheet-backdrop").classList.remove("show"); };
  $("reconnect-btn").onclick = () => { $("sheet-backdrop").classList.remove("show"); hydrateAndConnect(); };
  $("unpair-btn").onclick = () => {
    $("sheet-backdrop").classList.remove("show");
    clearTimeout(state.reconnectTimer);
    if (state.ws) { try { state.ws.close(); } catch {} state.ws = null; }
    clearCreds();
    state.entries.clear();
    state.pendingReplies = [];
    setPhase("disconnected");
    setView("pair");
  };

  // Boot: auto-connect directly when daemon is running in frictionless `--auth-mode local`.
  async function boot() {
    const hasCodeInHash = loadCreds();
    if (state.token && !hasCodeInHash) {
      await hydrateAndConnect();
      return;
    }
    if (!hasCodeInHash) {
      try {
        const res = await fetch(state.baseUrl.replace(/\/$/, "") + "/v1/health");
        if (res.ok) {
          const h = await res.json();
          if (h && h.local_open_auth === true) {
            state.localOpenAuth = true;
            await hydrateAndConnect();
            return;
          }
        }
      } catch {}
    }
    setView("pair");
  }
  boot();
})();
</script>
</body>
</html>
"##;
