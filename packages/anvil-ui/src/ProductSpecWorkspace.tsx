import React, { useCallback, useEffect, useRef, useState } from "react";
import {
  appendNewSection,
  appendToSectionBody,
  canTargetSection,
  describeSpecError,
  distinctChangeTitle,
  headingTitle,
  newHeadingCollision,
  operatorTopicKey,
  relocateSection,
  spliceSectionBody,
  type ProductSpecApi,
  type ProductSpecSectionDto,
  type ProjectProductSpecResponse,
  type ResolveProductSpecChangeResponse,
  type StageProductSpecChangeRequest,
} from "./productSpec";
import { ProductSpecChangeCard } from "./ProductSpecChangeCard";
import "./product-spec.css";

type Editor =
  | { kind: "document"; baseline: string; text: string; why: string }
  | {
      kind: "section";
      section: ProductSpecSectionDto;
      mode: "replace" | "append";
      text: string;
      why: string;
    }
  | { kind: "new_section"; heading: string; text: string; why: string };

type Notice = { text: string; tone: "ok" | "error" | "drift" };

/** Unsaved editors keyed by project, so switching tabs or projects never discards a draft. */
const editorCache = new Map<string, Editor>();

export interface ProductSpecWorkspaceProps<P = unknown> {
  projectId: string;
  api: ProductSpecApi<P>;
  renderMarkdown: (content: string) => React.ReactNode;
  /** Change this value to re-read the spec quietly (e.g. when Inbox spec cards change). */
  refreshKey?: string;
  onSaved?: (projectId: string) => void;
  onStaged?: () => void;
  onChangeResolved?: (result: ResolveProductSpecChangeResponse<P>) => void;
}

export function ProductSpecWorkspace<P = unknown>(
  props: ProductSpecWorkspaceProps<P>
): React.ReactElement {
  // Remount per project so no state can leak from one project's spec into another's.
  return <Workspace key={props.projectId} {...props} />;
}

function Workspace<P>({
  projectId,
  api,
  renderMarkdown,
  refreshKey = "",
  onSaved,
  onStaged,
  onChangeResolved,
}: ProductSpecWorkspaceProps<P>): React.ReactElement {
  const [data, setData] = useState<ProjectProductSpecResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [selectedHeading, setSelectedHeading] = useState<{ heading: string; nth: number } | null>(
    null
  );
  const [editor, setEditorState] = useState<Editor | null>(
    () => editorCache.get(projectId) ?? null
  );
  const [preview, setPreview] = useState(false);
  const [busy, setBusy] = useState<"save" | "stage" | null>(null);
  const [notice, setNotice] = useState<Notice | null>(null);
  const requestSeq = useRef(0);
  const apiRef = useRef(api);
  apiRef.current = api;

  const setEditor = (next: Editor | null) => {
    if (next) editorCache.set(projectId, next);
    else editorCache.delete(projectId);
    setEditorState(next);
  };

  /** Merge a mutation or read response; older in-flight reads are ignored. */
  const accept = useCallback((res: Partial<ProjectProductSpecResponse>) => {
    requestSeq.current += 1;
    setData((prev) => ({ ...(prev ?? { ok: true }), ...res }) as ProjectProductSpecResponse);
  }, []);

  const load = useCallback(async () => {
    const seq = (requestSeq.current += 1);
    setLoading(true);
    try {
      const res = await apiRef.current.get(projectId);
      if (seq !== requestSeq.current) return;
      setData(res);
      setLoadError(null);
    } catch (err) {
      if (seq === requestSeq.current) setLoadError(describeSpecError(err));
    } finally {
      setLoading(false);
    }
  }, [projectId]);

  useEffect(() => {
    void load();
  }, [load, refreshKey]);

  const spec = data?.spec ?? null;
  const sections = data?.sections ?? [];
  const pending = data?.pending_changes ?? [];
  const exists = Boolean(spec?.exists);
  const path = spec?.relative_path ?? data?.canonical_rel_path ?? "docs/PRODUCT_SPEC.md";

  const selected = selectedHeading
    ? sections.filter((s) => s.heading === selectedHeading.heading)[selectedHeading.nth] ?? null
    : null;

  const openEditor = (next: Editor) => {
    setNotice(null);
    setPreview(false);
    setEditor(next);
  };

  const closeEditor = () => {
    setNotice(null);
    setPreview(false);
    setEditor(null);
  };

  /** Build the full next document from the freshest copy, or explain why that is unsafe. */
  const composeDocument = (
    current: Editor,
    latest: ProjectProductSpecResponse,
    overwrite: boolean
  ): { content: string } | { drift: string } => {
    const latestContent = latest.spec.exists ? latest.spec.content : "";
    if (current.kind === "document") {
      if (!overwrite && latestContent !== current.baseline) {
        return { drift: "The spec changed since you started editing." };
      }
      return { content: current.text };
    }
    if (current.kind === "new_section") {
      return { content: appendNewSection(latestContent, current.heading, current.text) };
    }
    const target = relocateSection(latest.sections ?? [], current.section);
    if (!target) {
      return { drift: `“${current.section.title}” was renamed or removed since you opened it.` };
    }
    if (current.mode === "append") {
      return {
        content: spliceSectionBody(
          latestContent,
          target,
          appendToSectionBody(target.body, current.text)
        ),
      };
    }
    if (!overwrite && target.body !== current.section.body) {
      return { drift: `“${current.section.title}” changed since you opened it.` };
    }
    return { content: spliceSectionBody(latestContent, target, current.text) };
  };

  const save = async (overwrite = false) => {
    if (!editor || busy) return;
    setBusy("save");
    setNotice(null);
    try {
      // Always write on top of what is on disk now, not what was loaded when editing began.
      const latest = await api.get(projectId);
      const composed = composeDocument(editor, latest, overwrite);
      if ("drift" in composed) {
        accept(latest);
        setNotice({ text: composed.drift, tone: "drift" });
        return;
      }
      const saved = await api.save(projectId, composed.content);
      accept(saved);
      closeEditor();
      setNotice({
        text:
          saved.spec.source_kind === "kb_fallback"
            ? "Saved to the project knowledge base. No local repo is bound on this node."
            : `Saved to ${saved.spec.relative_path ?? path}.`,
        tone: "ok",
      });
      onSaved?.(projectId);
    } catch (err) {
      setNotice({ text: describeSpecError(err), tone: "error" });
    } finally {
      setBusy(null);
    }
  };

  const stage = async () => {
    if (!editor || busy) return;
    setBusy("stage");
    setNotice(null);
    try {
      const base: { title: string; request: Omit<StageProductSpecChangeRequest, "title"> } =
        editor.kind === "document"
          ? {
              title: exists ? "Rewrite the full spec" : "Create the Product Spec",
              request: {
                change_kind: exists ? "amendment" : "initial_spec",
                mode: "replace_full",
                proposed_markdown: editor.text.trim(),
              },
            }
          : editor.kind === "new_section"
            ? {
                title: `Add ${headingTitle(editor.heading)}`,
                request: {
                  change_kind: "amendment",
                  mode: "append_section",
                  section_heading: `## ${headingTitle(editor.heading)}`,
                  proposed_markdown: editor.text.trim(),
                },
              }
            : {
                title: `${editor.mode === "replace" ? "Update" : "Extend"} ${editor.section.title}`,
                request: {
                  change_kind: "amendment",
                  mode: editor.mode === "replace" ? "replace_section" : "append_section",
                  section_heading: editor.section.heading,
                  // Carry the heading so nested headings in the body are never mistaken for it.
                  proposed_markdown:
                    editor.mode === "replace"
                      ? `${editor.section.heading}\n${editor.text.trim()}`
                      : editor.text.trim(),
                },
              };
      const title = distinctChangeTitle(base.title, pending);
      const nonce = `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`;
      const res = await api.stage(projectId, [
        {
          ...base.request,
          title,
          rationale: editor.why.trim() || undefined,
          topic_key: operatorTopicKey(title, nonce),
        },
      ]);
      const merged = pending.some((c) => c.prompt_id === res.cards[0]?.prompt_id);
      accept({ pending_changes: res.pending_changes });
      closeEditor();
      setNotice({
        text: merged
          ? "Updated the matching card that was already waiting for review."
          : "Sent to the Inbox. The spec stays as it is until the card is approved.",
        tone: "ok",
      });
      onStaged?.();
    } catch (err) {
      setNotice({ text: describeSpecError(err), tone: "error" });
    } finally {
      setBusy(null);
    }
  };

  const collision =
    editor?.kind === "new_section" ? newHeadingCollision(sections, editor.heading) : null;
  const textReady = Boolean(editor?.text.trim());
  const canSave =
    textReady && (editor?.kind !== "new_section" || Boolean(headingTitle(editor.heading)));
  const canStage =
    canSave &&
    !collision &&
    (editor?.kind !== "section" || canTargetSection(sections, editor.section));

  // Shown next to the editor's buttons while editing, otherwise at the top.
  const noticeBanner = notice && (
        <div
          className={`ps-alert ${notice.tone === "ok" ? "is-ok" : notice.tone === "drift" ? "is-warn" : "is-error"}`}
          role={notice.tone === "ok" ? "status" : "alert"}
        >
          <span>{notice.text}</span>
          {notice.tone === "drift" && editor && (
            <span className="ps-alert-actions">
              {(editor.kind === "document" ||
                relocateSection(
                  sections,
                  (editor as Extract<Editor, { kind: "section" }>).section
                ) !== null) && (
                <button type="button" className="ps-btn" onClick={() => void save(true)}>
                  Overwrite with my version
                </button>
              )}
              <button type="button" className="ps-btn" onClick={closeEditor}>
                Discard my draft
              </button>
            </span>
          )}
        </div>
      );

  return (
    <div className="ps-root ps-workspace">
      <header className="ps-head">
        <div className="ps-head-copy">
          <span className="ps-mono ps-path" title={spec?.absolute_path ?? undefined}>
            {path}
          </span>
          <span className="ps-muted">
            {!data
              ? loading
                ? "Loading…"
                : ""
              : exists
                ? `${spec!.source_kind === "kb_fallback" ? "Stored in the project knowledge base" : "Live from the repo"} · ${spec!.total_chars.toLocaleString()} characters`
                : "Not created yet"}
          </span>
        </div>
        <div className="ps-head-actions">
          {exists && !editor && (
            <>
              <button
                type="button"
                className="ps-btn"
                onClick={() =>
                  openEditor({ kind: "new_section", heading: "", text: "", why: "" })
                }
              >
                Add section
              </button>
              <button
                type="button"
                className="ps-btn"
                onClick={() =>
                  openEditor({
                    kind: "document",
                    baseline: spec!.content,
                    text: spec!.content,
                    why: "",
                  })
                }
              >
                Edit full document
              </button>
            </>
          )}
          <button
            type="button"
            className="ps-btn is-quiet"
            disabled={loading}
            onClick={() => void load()}
          >
            {loading ? "Refreshing…" : "Refresh"}
          </button>
        </div>
      </header>

      {loadError && (
        <div className="ps-alert is-error" role="alert">
          {loadError}
        </div>
      )}
      {!editor && noticeBanner}

      {pending.length > 0 && (
        <section className="ps-pending" aria-label="Changes waiting for review">
          <h3 className="ps-subhead">
            Waiting for your review <span className="ps-count">{pending.length}</span>
          </h3>
          {pending.map((change) => (
            <ProductSpecChangeCard
              key={change.prompt_id}
              change={change}
              api={api}
              renderMarkdown={renderMarkdown}
              hideProject
              onResolved={(result) => {
                accept({
                  spec: result.spec,
                  sections: result.sections,
                  pending_changes: result.pending_changes,
                });
                setNotice({
                  text: result.applied
                    ? `Applied “${change.title}”.`
                    : `Kept the current spec. “${change.title}” was rejected.`,
                  tone: "ok",
                });
                onChangeResolved?.(result);
              }}
            />
          ))}
        </section>
      )}

      {editor ? (
        <section className="ps-editor" aria-label="Spec editor">
          <div className="ps-editor-head">
            <h3 className="ps-subhead">
              {editor.kind === "document"
                ? exists
                  ? "Edit full document"
                  : "Create Product Spec"
                : editor.kind === "new_section"
                  ? "Add section"
                  : editor.section.title}
            </h3>
            {editor.kind === "section" && (
              <div className="ps-segment" role="group" aria-label="How to change this section">
                <button
                  type="button"
                  aria-pressed={editor.mode === "replace"}
                  onClick={() =>
                    editor.mode !== "replace" &&
                    setEditor({ ...editor, mode: "replace", text: editor.section.body })
                  }
                  disabled={editor.mode === "append" && Boolean(editor.text.trim())}
                >
                  Rewrite
                </button>
                <button
                  type="button"
                  aria-pressed={editor.mode === "append"}
                  onClick={() =>
                    editor.mode !== "append" && setEditor({ ...editor, mode: "append", text: "" })
                  }
                  disabled={
                    editor.mode === "replace" && editor.text !== editor.section.body
                  }
                >
                  Add to end
                </button>
              </div>
            )}
            <button
              type="button"
              className="ps-link"
              onClick={() => setPreview((v) => !v)}
              disabled={!textReady}
            >
              {preview ? "Back to Markdown" : "Preview"}
            </button>
          </div>

          {editor.kind === "new_section" && (
            <label className="ps-field">
              <span className="ps-label">Section title</span>
              <input
                className="ps-input"
                value={editor.heading}
                disabled={busy !== null}
                onChange={(e) => setEditor({ ...editor, heading: e.target.value })}
              />
              {collision && (
                <span className="ps-hint is-warn">
                  Too close to “{collision.title}” to send for review. Use a more specific title.
                </span>
              )}
            </label>
          )}

          {preview && textReady ? (
            <div className="ps-doc is-tall">{renderMarkdown(editor.text)}</div>
          ) : (
            <textarea
              className="ps-textarea"
              aria-label="Markdown"
              rows={editor.kind === "document" ? 24 : 12}
              value={editor.text}
              disabled={busy !== null}
              onChange={(e) => setEditor({ ...editor, text: e.target.value })}
            />
          )}

          <label className="ps-field">
            <span className="ps-label">Reason (shown on the review card)</span>
            <input
              className="ps-input"
              value={editor.why}
              disabled={busy !== null}
              onChange={(e) => setEditor({ ...editor, why: e.target.value })}
            />
          </label>

          {editor.kind === "section" && !canTargetSection(sections, editor.section) && (
            <p className="ps-hint">
              Another heading shares this title, so it can only be saved directly.
            </p>
          )}

          {noticeBanner}

          <div className="ps-actions">
            <button
              type="button"
              className="ps-btn is-primary"
              disabled={busy !== null || !canSave}
              onClick={() => void save()}
            >
              {busy === "save" ? "Saving…" : exists ? "Save to spec" : "Create spec"}
            </button>
            <button
              type="button"
              className="ps-btn"
              disabled={busy !== null || !canStage}
              onClick={() => void stage()}
            >
              {busy === "stage" ? "Sending…" : "Send for review"}
            </button>
            <button
              type="button"
              className="ps-btn is-quiet"
              disabled={busy !== null}
              onClick={closeEditor}
            >
              Discard
            </button>
          </div>
        </section>
      ) : data && !exists ? (
        <section className="ps-empty">
          <h3 className="ps-subhead">This project has no Product Spec</h3>
          <p className="ps-muted">
            Agents read it to decide what they can settle on their own and what to ask you.
          </p>
          <div className="ps-actions">
            {data.starter_template && (
              <button
                type="button"
                className="ps-btn is-primary"
                onClick={() =>
                  openEditor({
                    kind: "document",
                    baseline: "",
                    text: data.starter_template ?? "",
                    why: "",
                  })
                }
              >
                Start from template
              </button>
            )}
            <button
              type="button"
              className="ps-btn"
              onClick={() => openEditor({ kind: "document", baseline: "", text: "", why: "" })}
            >
              Start blank
            </button>
          </div>
        </section>
      ) : exists ? (
        <div className="ps-reader">
          <nav className="ps-outline" aria-label="Spec sections">
            <button
              type="button"
              aria-current={!selected}
              onClick={() => setSelectedHeading(null)}
            >
              Whole document
            </button>
            {sections
              .filter((s) => s.level >= 2)
              .map((s) => (
                <button
                  key={s.start_line}
                  type="button"
                  aria-current={selected?.start_line === s.start_line}
                  style={{ paddingLeft: 10 + (s.level - 2) * 12 }}
                  onClick={() =>
                    setSelectedHeading({
                      heading: s.heading,
                      nth: sections
                        .filter((o) => o.heading === s.heading)
                        .findIndex((o) => o.start_line === s.start_line),
                    })
                  }
                >
                  {s.title}
                </button>
              ))}
          </nav>
          <article className="ps-reading">
            {selected && (
              <div className="ps-actions is-top">
                <button
                  type="button"
                  className="ps-btn"
                  onClick={() =>
                    openEditor({
                      kind: "section",
                      section: selected,
                      mode: "replace",
                      text: selected.body,
                      why: "",
                    })
                  }
                >
                  Edit section
                </button>
              </div>
            )}
            <div className="ps-doc is-flat">
              {renderMarkdown(
                selected ? `${selected.heading}\n\n${selected.body}` : spec!.content
              )}
            </div>
          </article>
        </div>
      ) : null}
    </div>
  );
}
