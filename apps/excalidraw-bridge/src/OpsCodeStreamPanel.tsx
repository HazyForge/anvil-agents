import React, { useEffect, useMemo, useRef, useState } from "react";
import { BrowserHandoffOpsList } from "./BrowserHandoffPanel";
import type { BrowserHandoffSessionDto, OpsCodeRunDto, OpsCodeStreamEventDto } from "./types";

const MAX_OPS_RUNS = 24;
const MAX_CHUNKS_PER_RUN = 400;
const CHAT_OPS_RETENTION_MS = 90_000;

function formatCompactStatusLabel(run: OpsCodeRunDto): string {
  if (run.status === "running") return "LIVE";
  if (run.status === "ok") {
    return `exit 0${run.duration_ms != null ? ` · ${run.duration_ms}ms` : ""}`;
  }
  if (run.status === "cancelled") return "cancelled";
  if (run.status === "timed_out") return "timeout";
  return `exit ${run.exit_code ?? -1}`;
}

function latestOpsOutputLine(run: OpsCodeRunDto): string | null {
  for (let i = run.chunks.length - 1; i >= 0; i -= 1) {
    const lines = run.chunks[i].data
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter((l) => l.length > 0);
    if (lines.length > 0) return lines[lines.length - 1];
  }
  return null;
}

export function applyOpsCodeStreamEvent(
  prev: OpsCodeRunDto[],
  ev: OpsCodeStreamEventDto
): OpsCodeRunDto[] {
  const key = `${ev.exec_id}:${ev.node_id}`;
  const idx = prev.findIndex((r) => r.key === key);

  if (ev.type === "started") {
    const nextRun: OpsCodeRunDto =
      idx >= 0
        ? {
            ...prev[idx],
            status: "running",
            language: ev.language,
            caller: ev.caller,
            code_preview: ev.code_preview,
            cwd: ev.cwd,
            started_at_ms: ev.timestamp_ms,
          }
        : {
            key,
            exec_id: ev.exec_id,
            node_id: ev.node_id,
            node_label: ev.node_label,
            language: ev.language,
            caller: ev.caller,
            code_preview: ev.code_preview,
            cwd: ev.cwd,
            status: "running",
            truncated: false,
            started_at_ms: ev.timestamp_ms,
            chunks: [],
          };
    const next = idx >= 0 ? [...prev.slice(0, idx), nextRun, ...prev.slice(idx + 1)] : [...prev, nextRun];
    return next.length > MAX_OPS_RUNS ? next.slice(next.length - MAX_OPS_RUNS) : next;
  }

  if (ev.type === "chunk") {
    const existing: OpsCodeRunDto =
      idx >= 0
        ? prev[idx]
        : {
            key,
            exec_id: ev.exec_id,
            node_id: ev.node_id,
            node_label: ev.node_label,
            language: "python",
            caller: "ops",
            code_preview: "",
            status: "running",
            truncated: false,
            started_at_ms: Date.now(),
            chunks: [],
          };
    const nextChunks =
      existing.chunks.length < MAX_CHUNKS_PER_RUN
        ? [...existing.chunks, { stream: ev.stream, seq: ev.seq, data: ev.data }]
        : existing.chunks;
    const updated: OpsCodeRunDto = {
      ...existing,
      chunks: nextChunks,
      truncated: existing.truncated || existing.chunks.length >= MAX_CHUNKS_PER_RUN,
    };
    const next =
      idx >= 0 ? [...prev.slice(0, idx), updated, ...prev.slice(idx + 1)] : [...prev, updated];
    return next.length > MAX_OPS_RUNS ? next.slice(next.length - MAX_OPS_RUNS) : next;
  }

  // finished
  const status: OpsCodeRunDto["status"] = ev.cancelled
    ? "cancelled"
    : ev.timed_out
      ? "timed_out"
      : ev.ok
        ? "ok"
        : "failed";
  const existing: OpsCodeRunDto =
    idx >= 0
      ? prev[idx]
      : {
          key,
          exec_id: ev.exec_id,
          node_id: ev.node_id,
          node_label: ev.node_label,
          language: ev.language,
          caller: "ops",
          code_preview: "",
          status,
          truncated: ev.truncated,
          started_at_ms: ev.timestamp_ms,
          chunks: [],
        };
  const nextChunks =
    existing.chunks.length === 0 && ev.output_excerpt.trim().length > 0
      ? [{ stream: ev.ok ? "stdout" : "stderr", seq: 0, data: `${ev.output_excerpt}\n` }]
      : existing.chunks;
  const updated: OpsCodeRunDto = {
    ...existing,
    status,
    exit_code: ev.exit_code,
    duration_ms: ev.duration_ms,
    truncated: existing.truncated || ev.truncated,
    error: ev.error,
    finished_at_ms: ev.timestamp_ms,
    chunks: nextChunks,
  };
  const next =
    idx >= 0 ? [...prev.slice(0, idx), updated, ...prev.slice(idx + 1)] : [...prev, updated];
  return next.length > MAX_OPS_RUNS ? next.slice(next.length - MAX_OPS_RUNS) : next;
}

function OpsTerminalCard({
  run,
  onCancel,
  compact = false,
}: {
  run: OpsCodeRunDto;
  onCancel: (execId: string) => void;
  compact?: boolean;
}) {
  const preRef = useRef<HTMLPreElement | null>(null);
  const isRunning = run.status === "running";

  useEffect(() => {
    if (preRef.current) {
      preRef.current.scrollTop = preRef.current.scrollHeight;
    }
  }, [run.chunks.length, run.status]);

  const statusLabel =
    run.status === "running"
      ? "LIVE"
      : run.status === "ok"
        ? `exit 0${run.duration_ms != null ? ` · ${run.duration_ms}ms` : ""}`
        : run.status === "cancelled"
          ? "CANCELLED"
          : run.status === "timed_out"
            ? "TIMEOUT"
            : `exit ${run.exit_code ?? -1}`;

  return (
    <div className={`ops-term-card status-${run.status} ${compact ? "compact" : ""}`}>
      <div className="ops-term-head">
        <div className="ops-term-badges">
          <span className={`ops-term-dot ${run.status}`} />
          <span className="ops-term-node">{run.node_label}</span>
          <span className="ops-term-lang">{run.language}</span>
          <span className={`ops-term-status ${run.status}`}>{statusLabel}</span>
        </div>
        <div className="ops-term-actions">
          {isRunning && (
            <button
              type="button"
              className="ops-term-stop-btn"
              onClick={() => onCancel(run.exec_id)}
              title={`Cancel ${run.exec_id}`}
            >
              Stop
            </button>
          )}
        </div>
      </div>
      {run.code_preview && (
        <div className="ops-term-preview" title={run.code_preview}>
          $ {run.code_preview}
        </div>
      )}
      <pre ref={preRef} className="ops-term-output">
        {run.chunks.length === 0 ? (
          <span className="ops-term-placeholder">
            {isRunning ? "Streaming output…" : run.error ? "" : "(no output)"}
          </span>
        ) : (
          run.chunks.map((c, i) => (
            <span
              key={`${c.seq}-${i}`}
              className={c.stream === "stderr" ? "ops-chunk-stderr" : "ops-chunk-stdout"}
            >
              {c.data}
            </span>
          ))
        )}
        {run.error && <span className="ops-chunk-stderr">{`\n[error] ${run.error}`}</span>}
        {run.truncated && <span className="ops-term-placeholder">{"\n… (output truncated)"}</span>}
      </pre>
    </div>
  );
}

/**
 * Compact docked Ops activity strip perched between the Studio Chat message stream and composer.
 * Stays collapsed to a single unobtrusive line by default so incoming chat messages keep full
 * vertical real estate, while allowing 1-click live terminal peeking or jumping to the Ops tab.
 */
export function OpsCodeInlineChatStream({
  runs,
  onCancel,
  onOpenOpsTab,
}: {
  runs: OpsCodeRunDto[];
  onCancel: (execId: string) => void;
  onOpenOpsTab: () => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [dismissedBeforeMs, setDismissedBeforeMs] = useState(0);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const preRef = useRef<HTMLPreElement | null>(null);

  const hasFinishedRecent = useMemo(
    () =>
      runs.some(
        (r) =>
          r.status !== "running" &&
          (r.finished_at_ms ?? r.started_at_ms) > dismissedBeforeMs &&
          nowMs - (r.finished_at_ms ?? r.started_at_ms) < CHAT_OPS_RETENTION_MS
      ),
    [runs, dismissedBeforeMs, nowMs]
  );

  useEffect(() => {
    if (!hasFinishedRecent) return;
    const timer = window.setInterval(() => setNowMs(Date.now()), 5_000);
    return () => window.clearInterval(timer);
  }, [hasFinishedRecent]);

  const visible = useMemo(() => {
    const filtered = runs.filter((r) => {
      if (r.status === "running") return true;
      const doneAt = r.finished_at_ms ?? r.started_at_ms;
      if (doneAt <= dismissedBeforeMs) return false;
      return nowMs - doneAt < CHAT_OPS_RETENTION_MS;
    });
    return filtered.slice(-6);
  }, [runs, dismissedBeforeMs, nowMs]);

  const activeRuns = useMemo(
    () => visible.filter((r) => r.status === "running"),
    [visible]
  );

  const focused = useMemo(() => {
    if (visible.length === 0) return null;
    if (selectedKey) {
      const hit = visible.find((r) => r.key === selectedKey);
      if (hit) return hit;
    }
    return activeRuns[activeRuns.length - 1] ?? visible[visible.length - 1];
  }, [visible, activeRuns, selectedKey]);

  useEffect(() => {
    if (visible.length === 0 && expanded) {
      setExpanded(false);
    }
  }, [visible.length, expanded]);

  useEffect(() => {
    if (expanded && preRef.current) {
      preRef.current.scrollTop = preRef.current.scrollHeight;
    }
  }, [expanded, focused?.key, focused?.chunks.length, focused?.status]);

  if (!focused) return null;

  const activeCount = activeRuns.length;
  const isRunning = focused.status === "running";
  const cmdFirstLine = focused.code_preview?.split("\n")[0]?.trim() || "";
  const liveTicker = isRunning ? latestOpsOutputLine(focused) : null;
  const previewText = liveTicker || (cmdFirstLine ? `$ ${cmdFirstLine}` : "(terminal output)");

  return (
    <div className={`ops-inline-dock ${expanded ? "is-expanded" : "is-collapsed"} status-${focused.status}`}>
      <div className="ops-inline-dock-bar">
        <button
          type="button"
          className="ops-inline-dock-toggle"
          onClick={() => setExpanded((v) => !v)}
          aria-expanded={expanded}
          title={expanded ? "Collapse terminal peek" : "Peek live terminal output"}
        >
          <span className={`ops-term-dot ${activeCount > 0 ? "running" : focused.status}`} />
          <span className="ops-inline-dock-label">
            {activeCount > 0
              ? `Ops · ${activeCount} live`
              : `Recent Ops${visible.length > 1 ? ` (${visible.length})` : ""}`}
          </span>
          <span className="ops-inline-dock-node">{focused.node_label}</span>
          <span className="ops-inline-dock-lang">{focused.language}</span>
          <span className="ops-inline-dock-ticker" title={cmdFirstLine || previewText}>
            {previewText}
          </span>
          <span className={`ops-term-status ${focused.status}`}>
            {formatCompactStatusLabel(focused)}
          </span>
          <span className="ops-inline-dock-chevron" aria-hidden="true">
            {expanded ? "▴" : "▾"}
          </span>
        </button>

        <div className="ops-term-actions">
          {isRunning && (
            <button
              type="button"
              className="ops-term-stop-btn"
              onClick={() => onCancel(focused.exec_id)}
              title={`Cancel ${focused.exec_id}`}
            >
              Stop
            </button>
          )}
          <button
            type="button"
            className="mini-btn"
            onClick={onOpenOpsTab}
            title="Open full Ops tab"
          >
            Ops
          </button>
          {activeCount === 0 && (
            <button
              type="button"
              className="ops-inline-dock-dismiss"
              onClick={() => {
                setExpanded(false);
                setDismissedBeforeMs(Date.now());
              }}
              title="Dismiss recent Ops bar from chat"
              aria-label="Dismiss recent Ops bar"
            >
              ×
            </button>
          )}
        </div>
      </div>

      {expanded && (
        <div className="ops-inline-peek">
          {visible.length > 1 && (
            <div className="ops-inline-tabs" role="tablist" aria-label="Recent ops streams">
              {[...visible].reverse().map((r) => {
                const isSel = r.key === focused.key;
                return (
                  <button
                    key={r.key}
                    type="button"
                    role="tab"
                    aria-selected={isSel}
                    className={`ops-inline-tab ${isSel ? "active" : ""}`}
                    onClick={() => setSelectedKey(r.key)}
                  >
                    <span className={`ops-term-dot ${r.status}`} />
                    <span>{r.node_label}</span>
                    <span className="ops-inline-tab-lang">{r.language}</span>
                  </button>
                );
              })}
            </div>
          )}
          {focused.code_preview && (
            <div className="ops-term-preview" title={focused.code_preview}>
              $ {focused.code_preview.split("\n")[0]}
            </div>
          )}
          <pre ref={preRef} className="ops-term-output ops-inline-pre">
            {focused.chunks.length === 0 ? (
              <span className="ops-term-placeholder">
                {isRunning ? "Streaming output…" : focused.error ? "" : "(no output)"}
              </span>
            ) : (
              focused.chunks.map((c, i) => (
                <span
                  key={`${c.seq}-${i}`}
                  className={c.stream === "stderr" ? "ops-chunk-stderr" : "ops-chunk-stdout"}
                >
                  {c.data}
                </span>
              ))
            )}
            {focused.error && <span className="ops-chunk-stderr">{`\n[error] ${focused.error}`}</span>}
            {focused.truncated && (
              <span className="ops-term-placeholder">{"\n… (output truncated)"}</span>
            )}
          </pre>
        </div>
      )}
    </div>
  );
}

/** Dedicated Studio "Ops" tab: live cluster-wide stream viewer + direct quick script runner. */
export function OpsCodeTabView({
  runs,
  handoffs,
  nodes,
  connected,
  onRun,
  onCancel,
  onClearLocal,
  onInstallBrowserStack,
  onOpenHandoff,
  onCompleteHandoff,
  onCloseHandoff,
}: {
  runs: OpsCodeRunDto[];
  handoffs: BrowserHandoffSessionDto[];
  nodes: { label: string; online: boolean; role: string }[];
  connected: boolean;
  onRun: (opts: {
    target_node: string;
    language: string;
    code: string;
    timeout_secs?: number;
  }) => Promise<void>;
  onCancel: (execId: string) => void;
  onClearLocal: () => void;
  onInstallBrowserStack: (targetNode: string) => Promise<void>;
  onOpenHandoff: (sessionId: string) => void;
  onCompleteHandoff: (sessionId: string) => void;
  onCloseHandoff: (sessionId: string) => void;
}) {
  const [targetNode, setTargetNode] = useState<string>("all");
  const [language, setLanguage] = useState<string>("bash");
  const [code, setCode] = useState<string>(
    'echo "host=$(hostname) node=$ANVIL_OPS_NODE_LABEL up=$(uptime -p 2>/dev/null || uptime)"'
  );
  const [submitting, setSubmitting] = useState(false);
  const [installingBrowser, setInstallingBrowser] = useState(false);
  const [runError, setRunError] = useState<string | null>(null);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!code.trim() || submitting) return;
    setSubmitting(true);
    setRunError(null);
    try {
      await onRun({ target_node: targetNode, language, code });
    } catch (err) {
      setRunError(err instanceof Error ? err.message : String(err));
    } finally {
      setSubmitting(false);
    }
  };

  const orderedRuns = [...runs].reverse();

  return (
    <div className="ops-tab-root">
      <BrowserHandoffOpsList
        sessions={handoffs}
        onOpenSession={onOpenHandoff}
        onCompleteSession={onCompleteHandoff}
        onCloseSession={onCloseHandoff}
      />

      <div className="card ops-browser-card">
        <div className="card-title">
          <span>Browser &amp; CUA (`cua-driver`) Provisioning</span>
          <button
            type="button"
            className="primary-btn brw-sm-btn"
            disabled={!connected || installingBrowser}
            onClick={async () => {
              setInstallingBrowser(true);
              setRunError(null);
              try {
                await onInstallBrowserStack(targetNode);
              } catch (err) {
                setRunError(err instanceof Error ? err.message : String(err));
              } finally {
                setInstallingBrowser(false);
              }
            }}
          >
            {installingBrowser
              ? `Installing on ${targetNode}…`
              : `Install Chromium + cua-driver (${targetNode})`}
          </button>
        </div>
        <div className="ops-runner-hint">
          Hybrid mode uses signed-in BrowserOS neo when local/reachable and managed Chromium + Xvfb +{" "}
          <code>cua-driver</code> MCP on remote/headless peers (with Live Browser Handoff for logins,
          OAuth &amp; MFA).
        </div>
      </div>

      <form className="card ops-runner-form" onSubmit={handleSubmit}>
        <div className="card-title">
          <span>Run Ops Code (Streams Live to All Peers)</span>
        </div>
        <div className="ops-runner-controls">
          <label className="ops-field">
            <span>Target Node</span>
            <select value={targetNode} onChange={(e) => setTargetNode(e.target.value)}>
              <option value="all">all online nodes (excl. sandboxes)</option>
              <option value="local">local (leader)</option>
              {nodes.map((n) => (
                <option key={n.label} value={n.label}>
                  {n.label} ({n.role} · {n.online ? "online" : "offline"})
                </option>
              ))}
            </select>
          </label>
          <label className="ops-field">
            <span>Language</span>
            <select value={language} onChange={(e) => setLanguage(e.target.value)}>
              <option value="python">python</option>
              <option value="bash">bash</option>
              <option value="sh">sh</option>
              <option value="node">node</option>
              <option value="ruby">ruby</option>
              <option value="powershell">powershell</option>
            </select>
          </label>
        </div>
        <textarea
          className="ops-code-textarea"
          rows={4}
          value={code}
          onChange={(e) => setCode(e.target.value)}
          placeholder="Write Python, Bash, or Node diagnostic code…"
          spellCheck={false}
        />
        {runError && <div className="ops-runner-error">{runError}</div>}
        <div className="ops-runner-footer">
          <span className="ops-runner-hint">
            Output streams live here, in Chat, on /mobile PWA, and in CLI `ops watch`.
          </span>
          <button
            type="submit"
            className="primary-btn"
            disabled={!connected || submitting || !code.trim()}
          >
            {submitting ? "Running…" : "Run & Stream"}
          </button>
        </div>
      </form>

      <div className="card">
        <div className="card-title">
          <span>Live & Recent Streams ({orderedRuns.length})</span>
          {orderedRuns.length > 0 && (
            <button type="button" className="mini-btn" onClick={onClearLocal}>
              Clear View
            </button>
          )}
        </div>
        {orderedRuns.length === 0 ? (
          <div className="ops-empty-hint">
            No ops code executions streamed yet. Ask the Ops Agent in Chat (e.g.{" "}
            <code>check disk space and uptime across all nodes</code>) or run a snippet above.
          </div>
        ) : (
          <div className="ops-runs-list">
            {orderedRuns.map((run) => (
              <OpsTerminalCard key={run.key} run={run} onCancel={onCancel} />
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
