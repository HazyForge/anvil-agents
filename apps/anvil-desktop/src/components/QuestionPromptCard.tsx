import React, { useState } from "react";
import type {
  QuestionAnswerDto,
  QuestionPromptDto,
  QuestionPromptStatus,
  StructuredQuestionDto,
} from "../types";

interface QuestionPromptCardProps {
  prompt: QuestionPromptDto;
  onAnswer: (
    promptId: string,
    answers: QuestionAnswerDto[],
    destination?: string | null
  ) => Promise<void>;
  onDismiss: (promptId: string, reason?: string | null) => Promise<void>;
  onSelectProject?: (projectId: string) => void;
}

function statusBadgeLabel(status: QuestionPromptStatus): string {
  switch (status) {
    case "pending":
      return "Needs your answer";
    case "answered":
      return "✓ Answered";
    case "answered_by_pm":
      return "✓ Answered by PM";
    case "dismissed":
      return "Dismissed";
    case "expired":
      return "Expired";
    case "superseded":
      return "Superseded";
  }
}

export const QuestionPromptCard: React.FC<QuestionPromptCardProps> = ({
  prompt,
  onAnswer,
  onDismiss,
  onSelectProject,
}) => {
  const isPending = prompt.status === "pending";
  const [selections, setSelections] = useState<Record<string, string[]>>({});
  const [otherInputs, setOtherInputs] = useState<Record<string, string>>({});
  const [otherActive, setOtherActive] = useState<Record<string, boolean>>({});
  const [revealedSecrets, setRevealedSecrets] = useState<Record<string, boolean>>({});
  const [busyAction, setBusyAction] = useState<"submit" | "dismiss" | null>(null);
  const [errorText, setErrorText] = useState<string | null>(null);

  const toggleOption = (q: StructuredQuestionDto, label: string) => {
    if (!isPending || busyAction !== null) return;
    setErrorText(null);
    setSelections((prev) => {
      const cur = prev[q.id] ?? [];
      if (q.multi_select) {
        const exists = cur.includes(label);
        return {
          ...prev,
          [q.id]: exists ? cur.filter((v) => v !== label) : [...cur, label],
        };
      }
      return { ...prev, [q.id]: [label] };
    });
    if (!q.multi_select) {
      setOtherActive((prev) => ({ ...prev, [q.id]: false }));
    }
  };

  const toggleOther = (q: StructuredQuestionDto) => {
    if (!isPending || busyAction !== null) return;
    setErrorText(null);
    if (!q.multi_select) {
      setSelections((prev) => ({ ...prev, [q.id]: [] }));
      setOtherActive((prev) => ({ ...prev, [q.id]: true }));
    } else {
      setOtherActive((prev) => ({ ...prev, [q.id]: !prev[q.id] }));
    }
  };

  const collectAnswers = (): { answers: QuestionAnswerDto[]; missing: number } => {
    let missing = 0;
    const answers: QuestionAnswerDto[] = (prompt.questions ?? []).map((q) => {
      const selected = selections[q.id] ?? [];
      const options = q.options ?? [];
      const useOther =
        options.length === 0 ||
        Boolean(otherActive[q.id]) ||
        Boolean((otherInputs[q.id] ?? "").trim());
      const otherTrimmed = useOther ? (otherInputs[q.id] ?? "").trim() : "";
      if (selected.length === 0 && otherTrimmed.length === 0) {
        missing += 1;
      }
      return {
        question_id: q.id,
        selected,
        other_text: otherTrimmed.length > 0 ? otherTrimmed : null,
      };
    });
    return { answers, missing };
  };

  const { answers: draftAnswers, missing: missingCount } = collectAnswers();
  const canSubmit = isPending && missingCount === 0 && busyAction === null;

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!isPending || busyAction !== null) return;
    const { answers, missing } = collectAnswers();
    if (missing > 0) {
      setErrorText(
        missing === 1
          ? "Please select an option or enter a custom answer."
          : `Please answer all ${(prompt.questions ?? []).length} questions before submitting.`
      );
      return;
    }
    setBusyAction("submit");
    setErrorText(null);
    try {
      await onAnswer(prompt.prompt_id, answers, prompt.destination ?? null);
    } catch (err) {
      setErrorText(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  const handleDismiss = async () => {
    if (!isPending || busyAction !== null) return;
    setBusyAction("dismiss");
    setErrorText(null);
    try {
      await onDismiss(prompt.prompt_id, "Dismissed from Desktop chat");
    } catch (err) {
      setErrorText(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  const resolvedMap = new Map<string, QuestionAnswerDto>();
  for (const ans of prompt.answers ?? []) {
    resolvedMap.set(ans.question_id, ans);
  }

  const sourceTitle =
    prompt.source === "builder_harness"
      ? `${(prompt.harness || "Builder").toUpperCase()} · Live Question`
      : "Anvil Question";

  return (
    <form
      className={`qp-card status-${prompt.status} source-${prompt.source}`}
      data-prompt-id={prompt.prompt_id}
      onSubmit={handleSubmit}
    >
      <div className="qp-head">
        <div className="qp-source-group">
          <span className="qp-dot" aria-hidden="true" />
          <span className="qp-source-label">{sourceTitle}</span>
          {prompt.project_id && (
            <button
              type="button"
              className="qp-project-chip"
              onClick={() => onSelectProject?.(prompt.project_id!)}
            >
              {prompt.project_id}
            </button>
          )}
        </div>
        <span className={`qp-badge status-${prompt.status}`}>
          {statusBadgeLabel(prompt.status)}
        </span>
      </div>

      <div className="qp-title">{prompt.title}</div>
      {prompt.summary && <div className="qp-summary">{prompt.summary}</div>}

      <div className="qp-questions">
        {(prompt.questions ?? []).map((q, qIdx) => {
          const options = q.options ?? [];
          const chosen = selections[q.id] ?? [];
          const isOtherOn =
            options.length === 0 ||
            Boolean(otherActive[q.id]) ||
            (Boolean(q.multi_select) && Boolean((otherInputs[q.id] ?? "").trim()));
          const resolvedAns = resolvedMap.get(q.id);
          const resolvedVals = resolvedAns
            ? [
                ...(resolvedAns.selected ?? []),
                ...(resolvedAns.other_text ? [resolvedAns.other_text] : []),
              ]
            : [];

          return (
            <div key={q.id || `q-${qIdx}`} className="qp-question-block">
              <div className="qp-question-head">
                {q.header && <span className="qp-q-tag">{q.header}</span>}
                <span className="qp-q-text">{q.question}</span>
                {isPending && (
                  <span className="qp-q-hint">
                    {options.length === 0
                      ? q.is_secret
                        ? "Secret input"
                        : "Free response"
                      : q.multi_select
                        ? "Multi-select"
                        : "Single choice"}
                  </span>
                )}
              </div>

              {isPending ? (
                <div className="qp-options">
                  {options.map((opt) => {
                    const selected = chosen.includes(opt.label);
                    return (
                      <button
                        key={opt.label}
                        type="button"
                        className={`qp-option${selected ? " selected" : ""}`}
                        disabled={busyAction !== null}
                        aria-pressed={selected}
                        onClick={() => toggleOption(q, opt.label)}
                      >
                        <span
                          className={`qp-marker ${q.multi_select ? "multi" : "single"}${selected ? " checked" : ""}`}
                          aria-hidden="true"
                        >
                          {selected ? (q.multi_select ? "✓" : "●") : ""}
                        </span>
                        <span className="qp-option-copy">
                          <span className="qp-option-top">
                            <span className="qp-option-label">{opt.label}</span>
                            {opt.recommended && (
                              <span className="qp-rec-pill">Recommended</span>
                            )}
                          </span>
                          {opt.description && (
                            <span className="qp-option-desc">{opt.description}</span>
                          )}
                        </span>
                      </button>
                    );
                  })}

                  {(q.allow_other || options.length === 0) && (
                    <div className="qp-other-wrap">
                      {options.length > 0 && (
                        <button
                          type="button"
                          className={`qp-option${isOtherOn ? " selected" : ""}`}
                          disabled={busyAction !== null}
                          aria-pressed={isOtherOn}
                          onClick={() => toggleOther(q)}
                        >
                          <span
                            className={`qp-marker ${q.multi_select ? "multi" : "single"}${isOtherOn ? " checked" : ""}`}
                            aria-hidden="true"
                          >
                            {isOtherOn ? (q.multi_select ? "✓" : "●") : ""}
                          </span>
                          <span className="qp-option-label">Other (custom answer)</span>
                        </button>
                      )}
                      {isOtherOn && (
                        <div className="qp-other-input-row">
                          <input
                            type={q.is_secret && !revealedSecrets[q.id] ? "password" : "text"}
                            className="qp-other-input"
                            placeholder={
                              q.is_secret
                                ? "Enter secret value…"
                                : options.length > 0
                                  ? "Type custom answer…"
                                  : "Type your answer…"
                            }
                            value={otherInputs[q.id] ?? ""}
                            disabled={busyAction !== null}
                            onChange={(ev) => {
                              const val = ev.target.value;
                              setErrorText(null);
                              setOtherInputs((prev) => ({ ...prev, [q.id]: val }));
                              if (!q.multi_select && val.length > 0) {
                                setSelections((prev) => ({ ...prev, [q.id]: [] }));
                                setOtherActive((prev) => ({ ...prev, [q.id]: true }));
                              }
                            }}
                          />
                          {q.is_secret && (
                            <button
                              type="button"
                              className="btn-ghost-xs"
                              onClick={() =>
                                setRevealedSecrets((prev) => ({
                                  ...prev,
                                  [q.id]: !prev[q.id],
                                }))
                              }
                            >
                              {revealedSecrets[q.id] ? "Hide" : "Show"}
                            </button>
                          )}
                        </div>
                      )}
                    </div>
                  )}
                </div>
              ) : (
                <div className="qp-resolved-row">
                  {prompt.status === "dismissed" || prompt.status === "expired" ? (
                    <span className="qp-resolved-muted">No answer submitted</span>
                  ) : prompt.status === "superseded" ? (
                    <span className="qp-resolved-muted">
                      Superseded by newer or answered prompt
                    </span>
                  ) : resolvedVals.length > 0 ? (
                    resolvedVals.map((val, idx) => (
                      <span key={`${q.id}-res-${idx}`} className="qp-resolved-chip">
                        {q.is_secret ? "••••••" : val}
                      </span>
                    ))
                  ) : (
                    <span className="qp-resolved-muted">Resolved</span>
                  )}
                </div>
              )}
            </div>
          );
        })}
      </div>

      {errorText && <div className="qp-error">{errorText}</div>}

      {isPending ? (
        <div className="qp-actions">
          <button type="submit" className="btn-primary-sm" disabled={!canSubmit}>
            {busyAction === "submit"
              ? "Submitting…"
              : prompt.source === "builder_harness"
                ? "Send to Builder"
                : "Submit Answer"}
          </button>
          <button
            type="button"
            className="btn-ghost-sm"
            disabled={busyAction !== null}
            onClick={() => void handleDismiss()}
          >
            {busyAction === "dismiss" ? "Dismissing…" : "Dismiss"}
          </button>
          {draftAnswers.some((a) => (a.selected ?? []).length > 0 || a.other_text) &&
            missingCount > 0 && (
              <span className="qp-remaining">{missingCount} remaining</span>
            )}
        </div>
      ) : (
        prompt.resolved_by && (
          <div className="qp-foot">
            Resolved by <strong>{prompt.resolved_by}</strong>
          </div>
        )
      )}
    </form>
  );
};
