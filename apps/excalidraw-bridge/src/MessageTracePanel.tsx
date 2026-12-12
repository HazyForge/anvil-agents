import React, { useCallback, useEffect, useMemo, useState } from "react";
import { bridgeApi } from "./client";
import type {
  IsoTraceHighlight,
  MessageTraceDto,
  MessageTraceSummaryDto,
  VizEvent,
} from "./types";

interface MessageTracePanelProps {
  selectedMessageId: string | null;
  onSelectMessageId: (messageId: string | null) => void;
  onApplyTraceHighlight: (hl: IsoTraceHighlight | null) => void;
  activeHighlight: IsoTraceHighlight | null;
  onFocusIsoNode?: (nodeId: string) => void;
  onInspectBuilding?: (buildingId: string) => void;
  onOpenWorkItem?: (projectId: string, workItemId: string) => void;
  onOpenFileDiff?: (projectId: string, path: string, workerId?: string) => void;
  onNotify?: (msg: string, isError?: boolean) => void;
  timelineEvents?: VizEvent[];
  workbenchEpoch: number;
  onDetach?: () => void;
  isDetached?: boolean;
}

function fmtTime(iso?: string | null): string {
  if (!iso) return "—";
  try {
    return new Date(iso).toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    });
  } catch {
    return iso;
  }
}

export const MessageTracePanel: React.FC<MessageTracePanelProps> = ({
  selectedMessageId,
  onSelectMessageId,
  onApplyTraceHighlight,
  activeHighlight,
  onFocusIsoNode,
  onInspectBuilding,
  onOpenWorkItem,
  onOpenFileDiff,
  onNotify,
  timelineEvents = [],
  workbenchEpoch,
  onDetach,
  isDetached = false,
}) => {
  const [summaries, setSummaries] = useState<MessageTraceSummaryDto[]>([]);
  const [trace, setTrace] = useState<MessageTraceDto | null>(null);
  const [loadingList, setLoadingList] = useState(false);
  const [loadingTrace, setLoadingTrace] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadList = useCallback(async () => {
    setLoadingList(true);
    try {
      const res = await bridgeApi.listRecentMessageTraces(30);
      setSummaries(res.traces);
    } catch {
      // Fallback to timeline events in offline / replay mode
      const fallback: MessageTraceSummaryDto[] = [];
      let seq = 0;
      for (const ev of timelineEvents) {
        if (ev.type === "message_stored") {
          seq += 1;
          const id = typeof ev.id === "string" && ev.id ? ev.id : `m-${seq}`;
          const text = typeof ev.content === "string" ? ev.content : "";
          const dest = typeof ev.destination === "string" ? ev.destination : "local_chat";
          fallback.push({
            message_id: id,
            history_seq: typeof ev.seq === "number" ? ev.seq : seq,
            destination: dest,
            content_preview: text.slice(0, 120),
            timestamp: new Date().toISOString(),
            projects_count: 0,
            work_items_count: 0,
            has_response: false,
            has_active_work: false,
          });
        }
      }
      setSummaries(fallback.reverse());
    } finally {
      setLoadingList(false);
    }
  }, [timelineEvents]);

  useEffect(() => {
    void loadList();
  }, [loadList, workbenchEpoch]);

  const toHighlight = useCallback((t: MessageTraceDto): IsoTraceHighlight => {
    return {
      messageId: t.original_message.message_id,
      label: t.original_message.content.slice(0, 48),
      nodeIds: t.highlighted_node_ids,
      routeIds: t.highlighted_route_ids,
      beltKeys: t.highlighted_belt_keys,
      projectIds: t.highlighted_project_ids,
      filePaths: t.highlighted_file_paths,
    };
  }, []);

  const loadTrace = useCallback(
    async (msgId: string) => {
      setLoadingTrace(true);
      setError(null);
      try {
        const res = await bridgeApi.getMessageTrace(msgId);
        setTrace(res.trace);
        onApplyTraceHighlight(toHighlight(res.trace));
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err));
        setTrace(null);
      } finally {
        setLoadingTrace(false);
      }
    },
    [onApplyTraceHighlight, toHighlight]
  );

  useEffect(() => {
    if (selectedMessageId) {
      void loadTrace(selectedMessageId);
    } else {
      setTrace(null);
    }
  }, [selectedMessageId, loadTrace, workbenchEpoch]);

  const isHighlighted = useMemo(
    () =>
      Boolean(
        activeHighlight &&
          trace &&
          activeHighlight.messageId === trace.original_message.message_id
      ),
    [activeHighlight, trace]
  );

  const handleStopMessageWork = async () => {
    if (!trace) return;
    setStopping(true);
    try {
      const res = await bridgeApi.executeIntervention({
        action: "stop_message_work",
        message_id: trace.original_message.message_id,
        reason: "Stopped from Message Trace view",
      });
      onNotify?.(
        `Stop work (${res.intervention.ack_status}): ${res.intervention.ack_detail}`,
        res.intervention.ack_status === "failed"
      );
      void loadTrace(trace.original_message.message_id);
    } catch (err) {
      onNotify?.(
        `Stop failed: ${err instanceof Error ? err.message : String(err)}`,
        true
      );
    } finally {
      setStopping(false);
    }
  };

  return (
    <div className="wb-panel">
      <div className="wb-panel-toolbar">
        <select
          className="wb-select"
          value={selectedMessageId ?? ""}
          onChange={(e) => onSelectMessageId(e.target.value || null)}
          aria-label="Select chat message to trace"
        >
          <option value="">Choose a chat message to trace…</option>
          {summaries.map((s) => (
            <option key={s.message_id} value={s.message_id}>
              #{s.history_seq} · {s.content_preview.slice(0, 56)}
              {s.work_items_count > 0 ? ` (${s.work_items_count} work)` : ""}
            </option>
          ))}
        </select>
        <div className="wb-toolbar-actions">
          <button
            type="button"
            className="btn-ghost-xs"
            onClick={() => {
              void loadList();
              if (selectedMessageId) void loadTrace(selectedMessageId);
            }}
            disabled={loadingList || loadingTrace}
          >
            ↻
          </button>
          {activeHighlight && (
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={() => onApplyTraceHighlight(null)}
            >
              Un-dim Iso
            </button>
          )}
          {onDetach && !isDetached && (
            <button
              type="button"
              className="btn-ghost-xs"
              onClick={onDetach}
              title="Detach Message Trace window"
            >
              ⧉
            </button>
          )}
        </div>
      </div>

      {error && <div className="wb-alert-error">{error}</div>}

      <div className="wb-scroll-body">
        {!selectedMessageId ? (
          <div className="wb-empty-card">
            <strong>Follow any message through the entire factory</strong>
            <p className="wb-muted">
              Pick a message above (or click <em>Trace</em> on any message bubble in Chat) to
              highlight its full causal path in Iso and dim unrelated activity.
            </p>
            {summaries.length > 0 && (
              <div className="wb-list-compact" style={{ marginTop: 10 }}>
                {summaries.slice(0, 8).map((s) => (
                  <button
                    key={s.message_id}
                    type="button"
                    className="wb-trace-pick-row"
                    onClick={() => onSelectMessageId(s.message_id)}
                  >
                    <div className="wb-trace-pick-text">{s.content_preview}</div>
                    <div className="wb-meta-xs">
                      {s.projects_count} proj · {s.work_items_count} work ·{" "}
                      {s.has_response ? "replied" : "in flight"} · {fmtTime(s.timestamp)}
                    </div>
                  </button>
                ))}
              </div>
            )}
          </div>
        ) : loadingTrace && !trace ? (
          <div className="wb-empty-card">Tracing causal graph…</div>
        ) : trace ? (
          <div className="wb-trace-flow">
            <div className="wb-trace-actions-bar">
              <button
                type="button"
                className={isHighlighted ? "btn-primary-sm" : "btn-secondary-sm"}
                onClick={() =>
                  onApplyTraceHighlight(isHighlighted ? null : toHighlight(trace))
                }
              >
                {isHighlighted ? "★ Iso Highlighted" : "Highlight Path in Iso"}
              </button>
              <button
                type="button"
                className="btn-danger-sm"
                disabled={stopping}
                onClick={() => void handleStopMessageWork()}
                title="Cancel queued/active work and pause builders for this message"
              >
                {stopping ? "Stopping…" : "⏹ Stop All Work"}
              </button>
            </div>

            {/* 1. Original Message */}
            <div className="wb-stage-card">
              <div className="wb-stage-num">1</div>
              <div className="wb-stage-body">
                <div className="wb-stage-head">
                  <strong>Original Message</strong>
                  <span className="wb-meta-xs">
                    seq #{trace.original_message.history_seq} · {fmtTime(trace.original_message.timestamp)}
                  </span>
                </div>
                <div className="wb-stage-content">{trace.original_message.content}</div>
                <div className="wb-meta-xs">
                  {trace.original_message.sender} → {trace.original_message.destination}
                </div>
              </div>
            </div>

            {/* 2. Burst */}
            <div className={`wb-stage-card ${trace.burst ? "" : "muted"}`}>
              <div className="wb-stage-num">2</div>
              <div className="wb-stage-body">
                <div className="wb-stage-head">
                  <strong>Burst</strong>
                  {trace.burst && (
                    <span className="wb-pill-muted">{trace.burst.flush_reason}</span>
                  )}
                </div>
                {trace.burst ? (
                  <div className="wb-meta-xs">
                    ID <code>{trace.burst.burst_id}</code> · {trace.burst.message_ids.length}{" "}
                    message(s) flushed at {fmtTime(trace.burst.timestamp)}
                  </div>
                ) : (
                  <div className="wb-empty-xs">Direct / no burst batch recorded.</div>
                )}
              </div>
            </div>

            {/* 3. Categorized Clauses */}
            <div className={`wb-stage-card ${trace.clauses.length ? "" : "muted"}`}>
              <div className="wb-stage-num">3</div>
              <div className="wb-stage-body">
                <div className="wb-stage-head">
                  <strong>Categorized Clauses</strong>
                  <span className="wb-pill-muted">{trace.clauses.length}</span>
                </div>
                {trace.clauses.length === 0 ? (
                  <div className="wb-empty-xs">No clauses parsed yet.</div>
                ) : (
                  <div className="wb-list-compact">
                    {trace.clauses.map((c) => (
                      <div key={c.clause_index} className="wb-mini-row">
                        <span className="wb-pill-blue">{c.intent}</span>
                        <span>{c.text}</span>
                        <span className="wb-meta-xs">
                          {c.subject} ({c.confidence})
                        </span>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            </div>

            {/* 4. Routing Decisions */}
            <div className={`wb-stage-card ${trace.routing_decisions.length ? "" : "muted"}`}>
              <div className="wb-stage-num">4</div>
              <div className="wb-stage-body">
                <div className="wb-stage-head">
                  <strong>Routing Decisions</strong>
                  <span className="wb-pill-muted">{trace.routing_decisions.length}</span>
                </div>
                {trace.routing_decisions.length === 0 ? (
                  <div className="wb-empty-xs">No routing decisions recorded.</div>
                ) : (
                  <div className="wb-list-compact">
                    {trace.routing_decisions.map((r) => (
                      <button
                        key={r.route_id}
                        type="button"
                        className="wb-clickable-row"
                        onClick={() => onFocusIsoNode?.(r.target_node_id)}
                      >
                        <div className="wb-iv-head">
                          <strong>
                            {r.lane} → {r.target_label}
                          </strong>
                          <span className="wb-pill-muted">{r.action}</span>
                        </div>
                        {r.rationale && <div className="wb-meta-xs">{r.rationale}</div>}
                      </button>
                    ))}
                  </div>
                )}
              </div>
            </div>

            {/* 5. Projects Affected */}
            <div className={`wb-stage-card ${trace.projects_affected.length ? "" : "muted"}`}>
              <div className="wb-stage-num">5</div>
              <div className="wb-stage-body">
                <div className="wb-stage-head">
                  <strong>Projects Affected</strong>
                  <span className="wb-pill-muted">{trace.projects_affected.length}</span>
                </div>
                {trace.projects_affected.length === 0 ? (
                  <div className="wb-empty-xs">No projects touched.</div>
                ) : (
                  <div className="wb-chip-wrap">
                    {trace.projects_affected.map((p) => (
                      <button
                        key={p.project_id}
                        type="button"
                        className="btn-link-chip"
                        onClick={() => {
                          onFocusIsoNode?.(p.iso_node_id);
                          onInspectBuilding?.(`project:${p.project_id}`);
                        }}
                      >
                        {p.project_name}
                      </button>
                    ))}
                  </div>
                )}
              </div>
            </div>

            {/* 6. Work Items Created */}
            <div className={`wb-stage-card ${trace.work_items_created.length ? "" : "muted"}`}>
              <div className="wb-stage-num">6</div>
              <div className="wb-stage-body">
                <div className="wb-stage-head">
                  <strong>Work Items Created</strong>
                  <span className="wb-pill-muted">{trace.work_items_created.length}</span>
                </div>
                {trace.work_items_created.length === 0 ? (
                  <div className="wb-empty-xs">No work items created.</div>
                ) : (
                  <div className="wb-list-compact">
                    {trace.work_items_created.map((w) => (
                      <button
                        key={`${w.project_id}:${w.work_item_id}`}
                        type="button"
                        className="wb-clickable-row"
                        onClick={() => onOpenWorkItem?.(w.project_id, w.work_item_id)}
                      >
                        <div className="wb-iv-head">
                          <strong>{w.title}</strong>
                          <span className={`wb-pill-muted status-${w.status}`}>{w.status}</span>
                        </div>
                        <div className="wb-meta-xs">
                          {w.work_item_id} · {w.agent_name}
                          {w.assigned_machine ? ` @ ${w.assigned_machine}` : ""}
                        </div>
                      </button>
                    ))}
                  </div>
                )}
              </div>
            </div>

            {/* 7. Agents Dispatched */}
            <div className={`wb-stage-card ${trace.agents_dispatched.length ? "" : "muted"}`}>
              <div className="wb-stage-num">7</div>
              <div className="wb-stage-body">
                <div className="wb-stage-head">
                  <strong>Agents Dispatched</strong>
                  <span className="wb-pill-muted">{trace.agents_dispatched.length}</span>
                </div>
                {trace.agents_dispatched.length === 0 ? (
                  <div className="wb-empty-xs">No builder dispatches yet.</div>
                ) : (
                  <div className="wb-list-compact">
                    {trace.agents_dispatched.map((a) => (
                      <button
                        key={a.thread_id}
                        type="button"
                        className="wb-clickable-row"
                        onClick={() => {
                          onFocusIsoNode?.(a.iso_node_id);
                          onInspectBuilding?.(`builder:${a.project_id}:${a.harness}`);
                        }}
                      >
                        <div className="wb-iv-head">
                          <strong>
                            {a.harness} · {a.model}
                          </strong>
                          <span className="wb-pill-muted">{a.status}</span>
                        </div>
                        <div className="wb-meta-xs">
                          Node {a.worker_id} · {a.work_item_ids.join(", ") || a.project_id}
                        </div>
                      </button>
                    ))}
                  </div>
                )}
              </div>
            </div>

            {/* 8. Files Changed */}
            <div className={`wb-stage-card ${trace.files_changed.length ? "" : "muted"}`}>
              <div className="wb-stage-num">8</div>
              <div className="wb-stage-body">
                <div className="wb-stage-head">
                  <strong>Files Changed</strong>
                  <span className="wb-pill-muted">{trace.files_changed.length}</span>
                </div>
                {trace.files_changed.length === 0 ? (
                  <div className="wb-empty-xs">No file edits attributed yet.</div>
                ) : (
                  <div className="wb-list-compact">
                    {trace.files_changed.map((f, idx) => (
                      <button
                        key={`${f.project_id}:${f.path}:${idx}`}
                        type="button"
                        className="wb-clickable-row"
                        onClick={() => onOpenFileDiff?.(f.project_id, f.path, f.worker_id)}
                      >
                        <div className="wb-iv-head">
                          <code>{f.path}</code>
                          <span className="wb-mono-xs">
                            +{f.added_lines} / -{f.removed_lines}
                          </span>
                        </div>
                      </button>
                    ))}
                  </div>
                )}
              </div>
            </div>

            {/* 9. Verification */}
            <div className={`wb-stage-card ${trace.verification.length ? "" : "muted"}`}>
              <div className="wb-stage-num">9</div>
              <div className="wb-stage-body">
                <div className="wb-stage-head">
                  <strong>Verification</strong>
                  <span className="wb-pill-muted">{trace.verification.length}</span>
                </div>
                {trace.verification.length === 0 ? (
                  <div className="wb-empty-xs">No verification evidence attached yet.</div>
                ) : (
                  <div className="wb-list-compact">
                    {trace.verification.map((v, idx) => (
                      <div key={idx} className="wb-mini-row">
                        <span className={`wb-pill-muted status-${v.status}`}>{v.status}</span>
                        <strong>{v.title}</strong>
                        <span className="wb-meta-xs">{v.summary}</span>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            </div>

            {/* 10. Final Response */}
            <div className={`wb-stage-card ${trace.final_response ? "" : "muted"}`}>
              <div className="wb-stage-num">10</div>
              <div className="wb-stage-body">
                <div className="wb-stage-head">
                  <strong>Final Response</strong>
                  {trace.final_response && (
                    <span className="wb-meta-xs">
                      {fmtTime(trace.final_response.timestamp)}
                    </span>
                  )}
                </div>
                {trace.final_response ? (
                  <div className="wb-stage-content">
                    {trace.final_response.text_preview}
                    {trace.final_response.widgets_count > 0 && (
                      <div className="wb-meta-xs">
                        +{trace.final_response.widgets_count} widget(s)
                      </div>
                    )}
                  </div>
                ) : (
                  <div className="wb-empty-xs">No outbound reply delivered yet.</div>
                )}
              </div>
            </div>
          </div>
        ) : null}
      </div>
    </div>
  );
};
