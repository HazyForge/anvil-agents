/**
 * Display helpers for Execution Inbox question cards: readable bodies for proposals that arrive as
 * one text blob with fenced Markdown, and the empty-answer guard.
 */

export interface QuestionBodyBlock {
  /** `doc` is quoted Markdown lifted out of a ```markdown fence; `text` is the prose around it. */
  kind: "text" | "doc";
  markdown: string;
  /** The daemon cut this block short, so the full text is not in the card. */
  truncated: boolean;
}

/** `attached_tools.rs` quotes at most this many characters of a proposal into the question text. */
export const DAEMON_PREVIEW_CHARS = 1_200;

const DOC_FENCE_OPEN_RE = /^\s{0,3}(`{3,})\s*(?:markdown|md)\s*$/i;
/** A bare fence, or one glued to the end of a line that has no other backticks. */
const FENCE_CLOSE_RE = /^[^`]*`{3,}\s*$/;
const SPEC_QUOTE_LABEL_RE = /^(?:Current baseline|Proposed spec Markdown):\s*$/;

/** Drops a word the daemon cut in half and closes a code fence it left open. */
function finishTruncatedMarkdown(raw: string): string {
  const text = raw.trimEnd();
  const lastLineStart = text.lastIndexOf("\n") + 1;
  const lastLine = text.slice(lastLineStart);
  const lastSpace = lastLine.trimEnd().lastIndexOf(" ");
  const kept = lastSpace > 0 ? text.slice(0, lastLineStart + lastSpace).trimEnd() : text;
  const openFence = kept
    .split("\n")
    .reduce<string | null>((open, line) => {
      const marker = /^\s{0,3}(`{3,}|~{3,})/.exec(line)?.[1] ?? null;
      if (!marker) return open;
      return open === null ? marker : marker[0] === open[0] ? null : open;
    }, null);
  return openFence ? `${kept} …\n${openFence}` : `${kept} …`;
}

/**
 * Splits a question into prose and quoted documents. A ```markdown wrapper is removed so its
 * content renders as Markdown.
 */
export function splitQuestionBody(raw: string): QuestionBodyBlock[] {
  const blocks: QuestionBodyBlock[] = [];
  const pushProse = (lines: string[]) => {
    const markdown = lines.join("\n").trim();
    if (markdown) blocks.push({ kind: "text", markdown, truncated: false });
  };

  const lines = raw.replace(/\r\n/g, "\n").split("\n");
  let proseStart = 0;
  let i = 0;
  while (i < lines.length) {
    if (!DOC_FENCE_OPEN_RE.test(lines[i])) {
      i += 1;
      continue;
    }
    pushProse(lines.slice(proseStart, i));
    // The daemon's own wrapper can hold further fences, so its end is the last fence before the
    // next document. Any other block ends at its first closing fence.
    const isSpecQuote = SPEC_QUOTE_LABEL_RE.test(lines[i - 1] ?? "");
    let end = -1;
    for (let j = i + 1; j < lines.length && !DOC_FENCE_OPEN_RE.test(lines[j]); j += 1) {
      if (!FENCE_CLOSE_RE.test(lines[j])) continue;
      end = j;
      if (!isSpecQuote) break;
    }

    const doc = lines.slice(i + 1, end === -1 ? lines.length : end);
    let truncated = end === -1;
    if (end !== -1 && lines[end].trim().replace(/`+$/, "")) {
      // A preview cut mid-line can leave the closing fence glued to its last words.
      doc.push(lines[end].replace(/\s*`+\s*$/, ""));
      truncated = true;
    }
    const body = doc.join("\n");
    truncated ||= Array.from(body).length === DAEMON_PREVIEW_CHARS;
    if (body.trim()) {
      blocks.push({
        kind: "doc",
        markdown: truncated ? finishTruncatedMarkdown(body) : body.trim(),
        truncated,
      });
    }
    i = end === -1 ? lines.length : end + 1;
    proseStart = i;
  }
  pushProse(lines.slice(proseStart));
  return blocks;
}

/**
 * Technical details minus anything the card already shows, so the toggle never appears to hide
 * text that is still on screen. `null` means there is nothing left to disclose.
 */
export function hiddenTechnicalDetails(
  details: string | null | undefined,
  shownOnCard: Array<string | null | undefined>
): string | null {
  let rest = details?.trim() ?? "";
  for (const shown of shownOnCard) {
    const text = shown?.trim();
    if (!text) continue;
    for (const label of ["Raw summary:\n", "Raw execution summary:\n"]) {
      rest = rest.replace(`${label}${text}`, () => "").trim();
    }
    if (rest === text) rest = "";
  }
  return rest || null;
}

export interface QuestionDraftAnswer {
  selected: string[];
  other_text: string;
}

/** Whether any question has a picked option or non-blank text, i.e. there is something to send. */
export function hasQuestionAnswer(
  questionIds: string[],
  drafts: Readonly<Record<string, QuestionDraftAnswer>>
): boolean {
  return questionIds.some((id) => {
    const draft = drafts[id];
    return Boolean(draft && (draft.selected.length > 0 || draft.other_text.trim()));
  });
}
