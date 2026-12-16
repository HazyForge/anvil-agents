import React, { useMemo, useState } from "react";

export type ChatMarkdownVariant = "studio" | "desktop";

export interface ChatMarkdownProps {
  content: string;
  /** Selects Studio (`chat-md-*`) vs Desktop (`md-*`) CSS classes without changing app stylesheets. */
  variant?: ChatMarkdownVariant;
  /** Optional external URL opener (e.g. Tauri `desktopApi.openExternal`). */
  onOpenExternal?: (href: string) => void;
  /** Whether fenced code blocks render a header with Copy button (default true for desktop, false for studio). */
  showCodeCopy?: boolean;
  /** Optional custom code block renderer (e.g. to supply custom SVG copy icons). */
  renderCodeBlock?: (lang: string, code: string, key: string) => React.ReactNode;
}

type Alignment = "left" | "center" | "right" | null;

export type BlockNode =
  | { type: "heading"; level: number; text: string }
  | { type: "code"; lang: string; code: string }
  | { type: "hr" }
  | { type: "blockquote"; blocks: BlockNode[] }
  | { type: "list"; ordered: boolean; start: number; items: ListItemNode[] }
  | { type: "table"; headers: string[]; alignments: Alignment[]; rows: string[][] }
  | { type: "paragraph"; lines: string[] };

export interface ListItemNode {
  checked: boolean | null;
  text: string;
  children: BlockNode[];
}

const HEADING_RE = /^\s{0,3}(#{1,6})(?:\s+(.*?))?\s*#*\s*$/;
const FENCE_OPEN_RE = /^\s{0,3}(`{3,}|~{3,})([^\n]*)$/;
const HR_RE = /^\s{0,3}(?:(?:\*\s*){3,}|(?:-\s*){3,}|(?:_\s*){3,})$/;
const BLOCKQUOTE_RE = /^\s{0,3}>\s?(.*)$/;
const UL_ITEM_RE = /^(\s*)([-*+])\s+(.*)$/;
const OL_ITEM_RE = /^(\s*)(\d{1,9})[.)]\s+(.*)$/;
const TASK_RE = /^\[( |x|X)\]\s+(.*)$/;
const TABLE_SEP_RE = /^\s*\|?(?:\s*:?-{3,}:?\s*\|)+\s*:?-{3,}:?\s*\|?\s*$/;

export function isSafeHref(raw: string, allowRelative = true): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (allowRelative) {
    if (trimmed.startsWith("/") && !trimmed.startsWith("//")) return trimmed;
    if (trimmed.startsWith("#")) return trimmed;
  }
  try {
    const url = new URL(trimmed);
    if (url.protocol === "http:" || url.protocol === "https:" || url.protocol === "mailto:") {
      return url.href;
    }
  } catch {
    return null;
  }
  return null;
}

function splitTableRow(line: string): string[] {
  let inner = line.trim();
  if (inner.startsWith("|")) inner = inner.slice(1);
  if (inner.endsWith("|") && !inner.endsWith("\\|")) inner = inner.slice(0, -1);
  const cells: string[] = [];
  let cur = "";
  let inCode = false;
  for (let i = 0; i < inner.length; i++) {
    const ch = inner[i];
    if (ch === "\\" && i + 1 < inner.length && inner[i + 1] === "|") {
      cur += "|";
      i++;
      continue;
    }
    if (ch === "`") {
      inCode = !inCode;
      cur += ch;
      continue;
    }
    if (ch === "|" && !inCode) {
      cells.push(cur.trim());
      cur = "";
      continue;
    }
    cur += ch;
  }
  cells.push(cur.trim());
  return cells;
}

function parseAlignments(sepLine: string): Alignment[] {
  return splitTableRow(sepLine).map((cell) => {
    const t = cell.trim();
    const left = t.startsWith(":");
    const right = t.endsWith(":");
    if (left && right) return "center";
    if (right) return "right";
    if (left) return "left";
    return null;
  });
}

function isTableStart(lines: string[], idx: number): boolean {
  if (idx + 1 >= lines.length) return false;
  const header = lines[idx];
  const sep = lines[idx + 1];
  if (!header.includes("|") || !TABLE_SEP_RE.test(sep)) return false;
  return splitTableRow(header).length >= 2;
}

function isBlockBoundary(lines: string[], idx: number): boolean {
  const line = lines[idx];
  if (!line.trim()) return true;
  if (FENCE_OPEN_RE.test(line)) return true;
  if (HEADING_RE.test(line)) return true;
  if (HR_RE.test(line)) return true;
  if (BLOCKQUOTE_RE.test(line)) return true;
  if (UL_ITEM_RE.test(line) || OL_ITEM_RE.test(line)) return true;
  if (isTableStart(lines, idx)) return true;
  return false;
}

function measureIndent(line: string): number {
  let n = 0;
  while (n < line.length && (line[n] === " " || line[n] === "\t")) {
    n += line[n] === "\t" ? 2 : 1;
  }
  return n;
}

function parseList(
  lines: string[],
  startIdx: number
): { node: Extract<BlockNode, { type: "list" }>; nextIdx: number } {
  const firstLine = lines[startIdx];
  const ulFirst = UL_ITEM_RE.exec(firstLine);
  const olFirst = ulFirst ? null : OL_ITEM_RE.exec(firstLine);
  const ordered = Boolean(olFirst);
  const baseIndent = (ulFirst ? ulFirst[1] : olFirst![1]).length;
  const startNum = olFirst ? Number(olFirst[2]) : 1;

  const items: ListItemNode[] = [];
  let i = startIdx;

  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      let look = i + 1;
      while (look < lines.length && !lines[look].trim()) look++;
      if (look >= lines.length) break;
      const nextLine = lines[look];
      const nextMatch = ordered ? OL_ITEM_RE.exec(nextLine) : UL_ITEM_RE.exec(nextLine);
      if (nextMatch && nextMatch[1].length === baseIndent) {
        i = look;
        continue;
      }
      break;
    }

    const match = ordered ? OL_ITEM_RE.exec(line) : UL_ITEM_RE.exec(line);
    if (!match || match[1].length !== baseIndent) {
      break;
    }

    let rawText = match[3];
    let checked: boolean | null = null;
    if (!ordered) {
      const task = TASK_RE.exec(rawText);
      if (task) {
        checked = task[1].toLowerCase() === "x";
        rawText = task[2];
      }
    }

    const continuation: string[] = [];
    i++;

    while (i < lines.length) {
      const sub = lines[i];
      if (!sub.trim()) {
        let look = i + 1;
        while (look < lines.length && !lines[look].trim()) look++;
        if (look < lines.length && measureIndent(lines[look]) > baseIndent) {
          continuation.push("");
          i++;
          continue;
        }
        break;
      }

      const subIndent = measureIndent(sub);
      if (subIndent > baseIndent) {
        continuation.push(sub.slice(Math.min(subIndent, baseIndent + 2)));
        i++;
        continue;
      }

      if (isBlockBoundary(lines, i)) break;

      rawText += `\n${sub.trim()}`;
      i++;
    }

    const children = continuation.length > 0 ? parseBlocks(continuation) : [];
    items.push({ checked, text: rawText, children });
  }

  return {
    node: { type: "list", ordered, start: startNum, items },
    nextIdx: i,
  };
}

export function parseBlocks(lines: string[]): BlockNode[] {
  const blocks: BlockNode[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      i++;
      continue;
    }

    const fenceOpen = FENCE_OPEN_RE.exec(line);
    if (fenceOpen) {
      const marker = fenceOpen[1];
      const fenceChar = marker[0];
      const fenceLen = marker.length;
      const lang = fenceOpen[2].trim().split(/\s+/)[0] ?? "";
      const codeLines: string[] = [];
      i++;
      const closeRe = new RegExp(`^\\s{0,3}${fenceChar}{${fenceLen},}\\s*$`);
      while (i < lines.length && !closeRe.test(lines[i])) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length) i++;
      blocks.push({ type: "code", lang, code: codeLines.join("\n") });
      continue;
    }

    const heading = HEADING_RE.exec(line);
    if (heading) {
      blocks.push({
        type: "heading",
        level: heading[1].length,
        text: (heading[2] ?? "").trim(),
      });
      i++;
      continue;
    }

    if (HR_RE.test(line)) {
      blocks.push({ type: "hr" });
      i++;
      continue;
    }

    if (BLOCKQUOTE_RE.test(line)) {
      const inner: string[] = [];
      while (i < lines.length) {
        const bq = BLOCKQUOTE_RE.exec(lines[i]);
        if (!bq) break;
        inner.push(bq[1]);
        i++;
      }
      blocks.push({ type: "blockquote", blocks: parseBlocks(inner) });
      continue;
    }

    if (isTableStart(lines, i)) {
      const headers = splitTableRow(lines[i]);
      const alignments = parseAlignments(lines[i + 1]);
      const rows: string[][] = [];
      i += 2;
      while (i < lines.length && lines[i].trim() && lines[i].includes("|")) {
        if (FENCE_OPEN_RE.test(lines[i])) break;
        rows.push(splitTableRow(lines[i]));
        i++;
      }
      blocks.push({ type: "table", headers, alignments, rows });
      continue;
    }

    if (UL_ITEM_RE.test(line) || OL_ITEM_RE.test(line)) {
      const { node, nextIdx } = parseList(lines, i);
      blocks.push(node);
      i = nextIdx;
      continue;
    }

    const paraLines: string[] = [line];
    i++;
    while (i < lines.length && !isBlockBoundary(lines, i)) {
      paraLines.push(lines[i]);
      i++;
    }
    blocks.push({ type: "paragraph", lines: paraLines });
  }

  return blocks;
}

function isWordChar(ch: string | undefined): boolean {
  return ch !== undefined && /[A-Za-z0-9_]/.test(ch);
}

function findClosingDelimiter(
  text: string,
  from: number,
  delim: string,
  requireBoundaryAfter: boolean
): number {
  let i = from;
  while (i <= text.length - delim.length) {
    if (text[i] === "\\") {
      i += 2;
      continue;
    }
    if (text[i] === "`") {
      let tickLen = 1;
      while (i + tickLen < text.length && text[i + tickLen] === "`") tickLen++;
      const ticks = "`".repeat(tickLen);
      const endCode = text.indexOf(ticks, i + tickLen);
      if (endCode !== -1) {
        i = endCode + tickLen;
        continue;
      }
    }
    if (text.startsWith(delim, i)) {
      const prev = text[i - 1];
      const next = text[i + delim.length];
      const notEmpty = i > from;
      const notSpaceBefore = prev !== " " && prev !== "\t" && prev !== "\n";
      const boundaryOk = !requireBoundaryAfter || !isWordChar(next);
      if (delim.length === 1 && next === delim && text[i + 2] !== delim) {
        i += 2;
        continue;
      }
      if (delim.length === 2 && next === delim[0] && text[i + 3] !== delim[0] && notEmpty) {
        return i + 1;
      }
      if (notEmpty && notSpaceBefore && boundaryOk) {
        return i;
      }
    }
    i++;
  }
  return -1;
}

function findMatchingBracket(text: string, openIdx: number): number {
  let depth = 0;
  for (let i = openIdx; i < text.length; i++) {
    const ch = text[i];
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === "`") {
      let tickLen = 1;
      while (i + tickLen < text.length && text[i + tickLen] === "`") tickLen++;
      const end = text.indexOf("`".repeat(tickLen), i + tickLen);
      if (end !== -1) {
        i = end + tickLen - 1;
        continue;
      }
    }
    if (ch === "[") depth++;
    else if (ch === "]") {
      depth--;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function findMatchingParen(text: string, openIdx: number): number {
  let depth = 0;
  for (let i = openIdx; i < text.length; i++) {
    const ch = text[i];
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === "(") depth++;
    else if (ch === ")") {
      depth--;
      if (depth === 0) return i;
    }
  }
  return -1;
}

interface RenderContext {
  variant: ChatMarkdownVariant;
  allowRelativeHref: boolean;
  onOpenExternal?: (href: string) => void;
  showCodeCopy: boolean;
  renderCodeBlock?: (lang: string, code: string, key: string) => React.ReactNode;
}

function renderLink(
  key: string,
  safe: string,
  children: React.ReactNode,
  ctx: RenderContext
): React.ReactNode {
  const cls = ctx.variant === "desktop" ? "md-link" : "chat-md-link";
  return (
    <a
      key={key}
      href={safe}
      target="_blank"
      rel="noopener noreferrer"
      className={cls}
      onClick={
        ctx.onOpenExternal
          ? (e) => {
              e.preventDefault();
              ctx.onOpenExternal!(safe);
            }
          : undefined
      }
    >
      {children}
    </a>
  );
}

export function renderInline(
  text: string,
  keyPrefix: string,
  ctx?: Partial<RenderContext>
): React.ReactNode[] {
  const rctx: RenderContext = {
    variant: ctx?.variant ?? "studio",
    allowRelativeHref: ctx?.allowRelativeHref ?? (ctx?.variant ?? "studio") === "studio",
    onOpenExternal: ctx?.onOpenExternal,
    showCodeCopy: ctx?.showCodeCopy ?? (ctx?.variant ?? "studio") === "desktop",
    renderCodeBlock: ctx?.renderCodeBlock,
  };
  const codeCls = rctx.variant === "desktop" ? "md-inline-code" : "chat-md-code";

  const out: React.ReactNode[] = [];
  let buf = "";
  let i = 0;
  let k = 0;

  const flush = () => {
    if (buf) {
      out.push(buf);
      buf = "";
    }
  };

  while (i < text.length) {
    const ch = text[i];

    if (ch === "\n") {
      flush();
      out.push(<br key={`${keyPrefix}-br-${k++}`} />);
      i++;
      continue;
    }

    if (ch === "\\" && i + 1 < text.length && /[\\`*_{}[\]()#+\-.!|~>]/.test(text[i + 1])) {
      buf += text[i + 1];
      i += 2;
      continue;
    }

    if (ch === "`") {
      let tickLen = 1;
      while (i + tickLen < text.length && text[i + tickLen] === "`") tickLen++;
      const ticks = "`".repeat(tickLen);
      const end = text.indexOf(ticks, i + tickLen);
      if (end !== -1) {
        flush();
        let code = text.slice(i + tickLen, end);
        if (code.length >= 2 && code.startsWith(" ") && code.endsWith(" ") && code.trim().length > 0) {
          code = code.slice(1, -1);
        }
        out.push(
          <code key={`${keyPrefix}-c-${k++}`} className={codeCls}>
            {code}
          </code>
        );
        i = end + tickLen;
        continue;
      }
    }

    if (ch === "[") {
      const closeBracket = findMatchingBracket(text, i);
      if (closeBracket !== -1 && text[closeBracket + 1] === "(") {
        const closeParen = findMatchingParen(text, closeBracket + 1);
        if (closeParen !== -1) {
          const label = text.slice(i + 1, closeBracket);
          const rawUrl = text.slice(closeBracket + 2, closeParen).trim();
          const urlPart = rawUrl.split(/\s+/)[0] ?? "";
          const safe = isSafeHref(urlPart, rctx.allowRelativeHref);
          if (safe) {
            flush();
            out.push(
              renderLink(
                `${keyPrefix}-a-${k++}`,
                safe,
                renderInline(label, `${keyPrefix}-a${k}`, rctx),
                rctx
              )
            );
            i = closeParen + 1;
            continue;
          }
        }
      }
    }

    if (
      ch === "h" &&
      (text.startsWith("https://", i) || text.startsWith("http://", i)) &&
      !isWordChar(text[i - 1])
    ) {
      let end = i;
      while (end < text.length && !/[\s<>"'`]/.test(text[end])) end++;
      while (end > i && /[.,;:!?)]/.test(text[end - 1])) {
        if (text[end - 1] === ")") {
          const slice = text.slice(i, end);
          const opens = (slice.match(/\(/g) ?? []).length;
          const closes = (slice.match(/\)/g) ?? []).length;
          if (closes <= opens) break;
        }
        end--;
      }
      const rawUrl = text.slice(i, end);
      const safe = isSafeHref(rawUrl, rctx.allowRelativeHref);
      if (safe) {
        flush();
        out.push(renderLink(`${keyPrefix}-u-${k++}`, safe, rawUrl, rctx));
        i = end;
        continue;
      }
    }

    if (
      (text.startsWith("***", i) || text.startsWith("___", i)) &&
      text[i + 3] &&
      text[i + 3] !== " "
    ) {
      const delim = text.slice(i, i + 3);
      const isUnderscore = ch === "_";
      if (!isUnderscore || !isWordChar(text[i - 1])) {
        const end = findClosingDelimiter(text, i + 3, delim, isUnderscore);
        if (end !== -1) {
          flush();
          out.push(
            <strong key={`${keyPrefix}-bi-${k++}`}>
              <em>{renderInline(text.slice(i + 3, end), `${keyPrefix}-bi${k}`, rctx)}</em>
            </strong>
          );
          i = end + 3;
          continue;
        }
      }
    }

    if (
      (text.startsWith("**", i) || text.startsWith("__", i)) &&
      text[i + 2] &&
      text[i + 2] !== " "
    ) {
      const delim = text.slice(i, i + 2);
      const isUnderscore = ch === "_";
      if (!isUnderscore || !isWordChar(text[i - 1])) {
        const end = findClosingDelimiter(text, i + 2, delim, isUnderscore);
        if (end !== -1) {
          flush();
          out.push(
            <strong key={`${keyPrefix}-b-${k++}`}>
              {renderInline(text.slice(i + 2, end), `${keyPrefix}-b${k}`, rctx)}
            </strong>
          );
          i = end + 2;
          continue;
        }
      }
    }

    if (text.startsWith("~~", i) && text[i + 2] && text[i + 2] !== " ") {
      const end = findClosingDelimiter(text, i + 2, "~~", false);
      if (end !== -1) {
        flush();
        out.push(
          <del key={`${keyPrefix}-s-${k++}`}>
            {renderInline(text.slice(i + 2, end), `${keyPrefix}-s${k}`, rctx)}
          </del>
        );
        i = end + 2;
        continue;
      }
    }

    if ((ch === "*" || ch === "_") && text[i + 1] && text[i + 1] !== " " && text[i + 1] !== ch) {
      const isUnderscore = ch === "_";
      if (!isUnderscore || !isWordChar(text[i - 1])) {
        const end = findClosingDelimiter(text, i + 1, ch, isUnderscore);
        if (end !== -1) {
          flush();
          out.push(
            <em key={`${keyPrefix}-i-${k++}`}>
              {renderInline(text.slice(i + 1, end), `${keyPrefix}-i${k}`, rctx)}
            </em>
          );
          i = end + 1;
          continue;
        }
      }
    }

    buf += ch;
    i++;
  }

  flush();
  return out;
}

const DefaultCopyCodeFence: React.FC<{ lang: string; code: string }> = ({ lang, code }) => {
  const [copied, setCopied] = useState(false);
  const handleCopy = () => {
    navigator.clipboard?.writeText(code).then(() => {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1600);
    });
  };
  return (
    <div className="md-code-block">
      <div className="md-code-header">
        <span className="md-code-lang">{lang || "code"}</span>
        <button type="button" className="md-copy-btn" onClick={handleCopy}>
          {copied ? "✓ Copied" : "Copy"}
        </button>
      </div>
      <pre className="md-pre">
        <code>{code}</code>
      </pre>
    </div>
  );
};

function renderBlocks(
  blocks: BlockNode[],
  keyPrefix: string,
  ctx: RenderContext
): React.ReactNode[] {
  const isDesktop = ctx.variant === "desktop";
  return blocks.map((block, idx) => {
    const key = `${keyPrefix}-${idx}`;
    switch (block.type) {
      case "heading": {
        const level = Math.min(6, Math.max(1, block.level));
        const cls = isDesktop ? `md-h md-h${level}` : `chat-md-h chat-md-h${level}`;
        const Tag = `h${level}` as "h1" | "h2" | "h3" | "h4" | "h5" | "h6";
        return (
          <Tag key={key} className={cls}>
            {renderInline(block.text, key, ctx)}
          </Tag>
        );
      }
      case "code":
        if (ctx.renderCodeBlock) {
          return ctx.renderCodeBlock(block.lang, block.code, key);
        }
        if (ctx.showCodeCopy || isDesktop) {
          return <DefaultCopyCodeFence key={key} lang={block.lang} code={block.code} />;
        }
        return (
          <div key={key} className="chat-md-pre-wrap">
            {block.lang && <div className="chat-md-pre-lang">{block.lang}</div>}
            <pre className="chat-md-pre">
              <code>{block.code}</code>
            </pre>
          </div>
        );
      case "hr":
        return <hr key={key} className={isDesktop ? "md-hr" : "chat-md-hr"} />;
      case "blockquote":
        return (
          <blockquote key={key} className={isDesktop ? "md-blockquote" : "chat-md-quote"}>
            {renderBlocks(block.blocks, `${key}-q`, ctx)}
          </blockquote>
        );
      case "list": {
        const items = block.items.map((item, itemIdx) => {
          const itemKey = `${key}-li-${itemIdx}`;
          const liCls = isDesktop
            ? "md-li"
            : item.checked !== null
              ? "chat-md-task-item"
              : undefined;
          const boxCls = isDesktop
            ? `md-task-box ${item.checked ? "checked" : ""}`
            : `chat-md-checkbox ${item.checked ? "checked" : ""}`;
          return (
            <li key={itemKey} className={liCls}>
              {item.checked !== null && (
                <span className={boxCls} aria-hidden="true">
                  {item.checked ? "✓" : ""}
                </span>
              )}
              <span className={isDesktop ? undefined : "chat-md-li-body"}>
                {renderInline(item.text, itemKey, ctx)}
                {item.children.length > 0 && renderBlocks(item.children, `${itemKey}-sub`, ctx)}
              </span>
            </li>
          );
        });
        if (block.ordered) {
          return (
            <ol
              key={key}
              start={block.start !== 1 ? block.start : undefined}
              className={isDesktop ? "md-list ordered" : "chat-md-ol"}
            >
              {items}
            </ol>
          );
        }
        return (
          <ul key={key} className={isDesktop ? "md-list unordered" : "chat-md-ul"}>
            {items}
          </ul>
        );
      }
      case "table":
        return (
          <div key={key} className={isDesktop ? "md-table-wrap" : "chat-md-table-wrap"}>
            <table className={isDesktop ? "md-table" : "chat-md-table"}>
              <thead>
                <tr>
                  {block.headers.map((h, ci) => (
                    <th
                      key={`${key}-th-${ci}`}
                      style={
                        block.alignments[ci]
                          ? { textAlign: block.alignments[ci]! }
                          : isDesktop
                            ? { textAlign: "left" }
                            : undefined
                      }
                    >
                      {renderInline(h, `${key}-th-${ci}`, ctx)}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {block.rows.map((row, ri) => (
                  <tr key={`${key}-tr-${ri}`}>
                    {block.headers.map((_, ci) => (
                      <td
                        key={`${key}-td-${ri}-${ci}`}
                        style={
                          block.alignments[ci]
                            ? { textAlign: block.alignments[ci]! }
                            : isDesktop
                              ? { textAlign: "left" }
                              : undefined
                        }
                      >
                        {renderInline(row[ci] ?? "", `${key}-td-${ri}-${ci}`, ctx)}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        );
      case "paragraph":
        return (
          <p key={key} className={isDesktop ? "md-p" : "chat-md-p"}>
            {renderInline(block.lines.join("\n"), key, ctx)}
          </p>
        );
    }
  });
}

export const ChatMarkdown: React.FC<ChatMarkdownProps> = React.memo(
  ({ content, variant = "studio", onOpenExternal, showCodeCopy, renderCodeBlock }) => {
    const blocks = useMemo(() => {
      const normalized = content.replace(/\r\n?/g, "\n");
      return parseBlocks(normalized.split("\n"));
    }, [content]);

    if (blocks.length === 0) return null;
    const ctx: RenderContext = {
      variant,
      allowRelativeHref: variant === "studio",
      onOpenExternal,
      showCodeCopy: showCodeCopy ?? variant === "desktop",
      renderCodeBlock,
    };
    return (
      <div className={variant === "desktop" ? "chat-markdown" : "chat-md"}>
        {renderBlocks(blocks, "md", ctx)}
      </div>
    );
  }
);

ChatMarkdown.displayName = "ChatMarkdown";
