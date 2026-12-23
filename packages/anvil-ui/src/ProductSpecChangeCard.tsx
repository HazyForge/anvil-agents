import React, { useEffect, useMemo, useState } from "react";
import {
  applyModeSummary,
  changeKindLabel,
  describeSpecError,
  diffSectionReplacement,
  type ProductSpecApi,
  type ProductSpecChangeCardDto,
  type ProductSpecResolutionAction,
  type ResolveProductSpecChangeResponse,
} from "./productSpec";
import "./product-spec.css";

type OpenPanel = "edit" | "reject" | null;

interface CardDraft {
  panel: OpenPanel;
  markdown: string;
  note: string;
}

/**
 * Unsent edits keyed by prompt, so skipping ahead in triage, closing a drawer, or resolving a
 * sibling card never discards what the operator typed.
 */
const draftCache = new Map<string, CardDraft>();

export interface ProductSpecChangeCardProps<P = unknown> {
  change: ProductSpecChangeCardDto;
  api: ProductSpecApi<P>;
  renderMarkdown: (content: string) => React.ReactNode;
  /** `false` renders the proposal read-only (already answered, dismissed, expired…). */
  pending?: boolean;
  onResolved?: (result: ResolveProductSpecChangeResponse<P>) => void;
  onOpenSpec?: (projectId: string) => void;
  /** Hide the project label when the surrounding view already shows it. */
  hideProject?: boolean;
}

export function ProductSpecChangeCard<P = unknown>({
  change,
  api,
  renderMarkdown,
  pending = true,
  onResolved,
  onOpenSpec,
  hideProject = false,
}: ProductSpecChangeCardProps<P>): React.ReactElement {
  const [draft, setDraftState] = useState<CardDraft>(
    () =>
      draftCache.get(change.prompt_id) ?? {
        panel: null,
        markdown: change.proposed_markdown,
        note: "",
      }
  );
  const [busy, setBusy] = useState<ProductSpecResolutionAction | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [showDiff, setShowDiff] = useState(true);

  const setDraft = (patch: Partial<CardDraft>) => {
    setDraftState((prev) => {
      const next = { ...prev, ...patch };
      if (next.panel === null && next.markdown === change.proposed_markdown && !next.note) {
        draftCache.delete(change.prompt_id);
      } else {
        draftCache.set(change.prompt_id, next);
      }
      return next;
    });
  };

  // A still-open card can be re-proposed with new wording; follow it unless there are local edits.
  useEffect(() => {
    if (!draftCache.has(change.prompt_id)) {
      setDraftState((prev) => ({ ...prev, markdown: change.proposed_markdown }));
    }
  }, [change.prompt_id, change.proposed_markdown]);

  const diff = useMemo(() => diffSectionReplacement(change), [change]);
  const isConflict = change.change_kind === "conflict";
  const isInitial = change.change_kind === "initial_spec";
  const rejectLabel = isInitial ? "Reject" : "Keep baseline";

  const resolve = async (action: ProductSpecResolutionAction) => {
    if (busy) return;
    setBusy(action);
    setError(null);
    try {
      const note = draft.note.trim();
      const result = await api.resolve(change.project_id, change.prompt_id, {
        action,
        edited_markdown: action === "edit_and_approve" ? draft.markdown.trim() : undefined,
        note: action === "reject" && note ? note : undefined,
      });
      draftCache.delete(change.prompt_id);
      onResolved?.(result);
    } catch (err) {
      setError(describeSpecError(err));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className={`ps-root ps-change kind-${change.change_kind}`}>
      <div className="ps-change-meta">
        <span className={`ps-kind kind-${change.change_kind}`}>
          {changeKindLabel(change.change_kind)}
        </span>
        {!hideProject && <span className="ps-mono">{change.project_id}</span>}
        <span className="ps-mono ps-path">{change.target_path}</span>
        {onOpenSpec && (
          <button
            type="button"
            className="ps-link"
            onClick={() => onOpenSpec(change.project_id)}
          >
            Open spec
          </button>
        )}
      </div>

      <h4 className="ps-change-title">{change.title}</h4>
      <p className="ps-effect">{applyModeSummary(change)}</p>

      {change.conflicting_instruction && (
        <blockquote className="ps-conflict">
          <span className="ps-label">Your instruction that conflicts</span>
          {change.conflicting_instruction}
        </blockquote>
      )}

      {change.rationale && (
        <p className="ps-rationale">
          <span className="ps-label">Why</span>
          {change.rationale}
        </p>
      )}

      {diff && showDiff ? (
        <div className="ps-pane">
          <span className="ps-label">Changes to the quoted baseline</span>
          <div className="ps-diff">
            {diff.map((line, idx) => (
              <div key={idx} className={`ps-diff-line is-${line.kind}`}>
                <span className="ps-diff-sign">
                  {line.kind === "add" ? "+" : line.kind === "remove" ? "−" : " "}
                </span>
                <span>{line.text || " "}</span>
              </div>
            ))}
          </div>
        </div>
      ) : (
        <div className={`ps-compare${change.baseline_excerpt ? "" : " is-single"}`}>
          {change.baseline_excerpt && (
            <div className="ps-pane">
              <span className="ps-label">Current baseline</span>
              <div className="ps-doc">{renderMarkdown(change.baseline_excerpt)}</div>
            </div>
          )}
          <div className="ps-pane is-proposed">
            <span className="ps-label">
              {change.mode === "append_section" ? "Text to add" : "Proposed"}
            </span>
            <div className="ps-doc">{renderMarkdown(change.proposed_markdown)}</div>
          </div>
        </div>
      )}
      {diff && (
        <button type="button" className="ps-link" onClick={() => setShowDiff((v) => !v)}>
          {showDiff ? "Show side by side" : "Show line changes"}
        </button>
      )}

      {pending && draft.panel === "edit" && (
        <div className="ps-panel">
          <label className="ps-label" htmlFor={`ps-edit-${change.prompt_id}`}>
            Edit before applying (Markdown)
          </label>
          <textarea
            id={`ps-edit-${change.prompt_id}`}
            className="ps-textarea"
            rows={Math.min(18, Math.max(6, draft.markdown.split("\n").length + 1))}
            value={draft.markdown}
            disabled={busy !== null}
            onChange={(e) => setDraft({ markdown: e.target.value })}
          />
        </div>
      )}
      {pending && draft.panel === "reject" && (
        <div className="ps-panel">
          <label className="ps-label" htmlFor={`ps-note-${change.prompt_id}`}>
            Note for the agent (optional)
          </label>
          <textarea
            id={`ps-note-${change.prompt_id}`}
            className="ps-textarea is-note"
            rows={2}
            value={draft.note}
            disabled={busy !== null}
            placeholder="Why the current spec should stand"
            onChange={(e) => setDraft({ note: e.target.value })}
          />
        </div>
      )}

      {error && (
        <div className="ps-alert is-error" role="alert">
          {error}
        </div>
      )}

      {pending && (
        <div className="ps-actions">
          {draft.panel === null && (
            <>
              <button
                type="button"
                className={isConflict ? "ps-btn" : "ps-btn is-primary"}
                disabled={busy !== null}
                onClick={() => void resolve("approve")}
              >
                {busy === "approve" ? "Applying…" : "Approve"}
              </button>
              <button
                type="button"
                className="ps-btn"
                disabled={busy !== null}
                onClick={() => setDraft({ panel: "edit" })}
              >
                Edit &amp; apply…
              </button>
              <button
                type="button"
                className="ps-btn"
                disabled={busy !== null}
                onClick={() => setDraft({ panel: "reject" })}
              >
                {rejectLabel}…
              </button>
            </>
          )}
          {draft.panel === "edit" && (
            <>
              <button
                type="button"
                className="ps-btn is-primary"
                disabled={busy !== null || !draft.markdown.trim()}
                onClick={() => void resolve("edit_and_approve")}
              >
                {busy ? "Applying…" : "Apply edited text"}
              </button>
              <button
                type="button"
                className="ps-btn"
                disabled={busy !== null || draft.markdown === change.proposed_markdown}
                onClick={() => setDraft({ markdown: change.proposed_markdown })}
              >
                Reset to proposal
              </button>
            </>
          )}
          {draft.panel === "reject" && (
            <button
              type="button"
              className="ps-btn is-primary"
              disabled={busy !== null}
              onClick={() => void resolve("reject")}
            >
              {busy ? "Saving…" : rejectLabel}
            </button>
          )}
          {draft.panel !== null && (
            <button
              type="button"
              className="ps-btn is-quiet"
              disabled={busy !== null}
              onClick={() => setDraft({ panel: null })}
            >
              Back
            </button>
          )}
        </div>
      )}
    </div>
  );
}
