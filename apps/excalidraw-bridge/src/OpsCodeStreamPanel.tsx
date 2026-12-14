import React, { useEffect, useRef, useState } from "react";
import { BrowserHandoffOpsList } from "./BrowserHandoffPanel";
import type { BrowserHandoffSessionDto, OpsCodeRunDto, OpsCodeStreamEventDto } from "./types";

const MAX_OPS_RUNS = 24;
const MAX_CHUNKS_PER_RUN = 400;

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

/** Inline live streaming terminal strip embedded directly inside the Studio Chat panel. */
export function OpsCodeInlineChatStream({
  runs,
  onCancel,
  onOpenOpsTab,
}: {
  runs: OpsCodeRunDto[];
  onCancel: (execId: string) => void;
  onOpenOpsTab: () => void;
}) {
  const [dismissedBeforeMs, setDismissedBeforeMs] = useState(0);
  const visible = runs.filter(
    (r) => r.status === "running" || (r.finished_at_ms ?? r.started_at_ms) > dismissedBeforeMs
  );
  if (visible.length === 0) return null;

  const recent = visible.slice(-3);
  const activeCount = visible.filter((r) => r.status === "running").length;

  return (
    <div className="ops-inline-wrap">
      <div className="ops-inline-bar">
        <span className="ops-inline-title">
          <span className={`ops-term-dot ${activeCount > 0 ? "running" : "ok"}`} />
          {activeCount > 0
            ? `Live Ops Stream (${activeCount} running)`
            : `Recent Ops Output (${recent.length})`}
        </span>
        <div className="ops-term-actions">
          <button type="button" className="mini-btn" onClick={onOpenOpsTab}>
            Open Ops Tab
          </button>
          {activeCount === 0 && (
            <button
              type="button"
              className="mini-btn"
              onClick={() => setDismissedBeforeMs(Date.now())}
            >
              Hide
            </button>
          )}
        </div>
      </div>
      {recent.map((run) => (
        <OpsTerminalCard key={run.key} run={run} onCancel={onCancel} compact />
      ))}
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
