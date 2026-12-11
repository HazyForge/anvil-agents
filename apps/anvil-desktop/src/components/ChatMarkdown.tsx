import React, { useMemo, useState } from "react";
import { desktopApi } from "../ipc";
import { CheckIcon, CopyIcon } from "./AnvilIcon";

interface ChatMarkdownProps {
  content: string;
}

type Alignment = "left" | "center" | "right" | null;

type BlockNode =
  | { type: "heading"; level: number; text: string }
  | { type: "code"; lang: string; code: string }
  | { type: "hr" }
  | { type: "blockquote"; blocks: BlockNode[] }
  | { type: "list"; ordered: boolean; start: number; items: ListItemNode[] }
  | { type: "table"; headers: string[]; alignments: Alignment[]; rows: string[][] }
  | { type: "paragraph"; lines: string[] };

interface ListItemNode {
  checked: boolean | null;
  text: string;
}

const HEADING_RE = /^\s{0,3}(#{1,6})(?:\s+(.*?))?\s*#*\s*$/;
const FENCE_OPEN_RE = /^\s{0,3}(`{3,}|~{3,})([^\n]*)$/;
const HR_RE = /^\s{0,3}(?:(?:\*\s*){3,}|(?:-\s*){3,}|(?:_\s*){3,})$/;
const BLOCKQUOTE_RE = /^\s{0,3}>\s?(.*)$/;
const UL_ITEM_RE = /^(\s*)([-*+])\s+(.*)$/;
const OL_ITEM_RE = /^(\s*)(\d{1,9})[.)]\s+(.*)$/;
const TASK_RE = /^\[( |x|X)\]\s+(.*)$/;
const TABLE_SEP_RE = /^\s*\|?(?:\s*:?-{3,}:?\s*\|)+\s*:?-{3,}:?\s*\|?\s*$/;

function isSafeHref(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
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

function parseBlocks(raw: string): BlockNode[] {
  const lines = raw.replace(/\r\n/g, "\n").split("\n");
  const blocks: BlockNode[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      i++;
      continue;
    }

    const fenceMatch = FENCE_OPEN_RE.exec(line);
    if (fenceMatch) {
      const marker = fenceMatch[1];
      const ch = marker[0];
      const len = marker.length;
      const lang = fenceMatch[2].trim().split(/\s+/)[0] || "";
      const codeLines: string[] = [];
      i++;
      while (i < lines.length) {
        const closeLine = lines[i];
        const trimmed = closeLine.trim();
        if (trimmed.startsWith(ch.repeat(len)) && trimmed.replace(new RegExp(`\\${ch}`, "g"), "") === "") {
          i++;
          break;
        }
        codeLines.push(closeLine);
        i++;
      }
      blocks.push({ type: "code", lang, code: codeLines.join("\n") });
      continue;
    }

    const headingMatch = HEADING_RE.exec(line);
    if (headingMatch) {
      blocks.push({
        type: "heading",
        level: headingMatch[1].length,
        text: (headingMatch[2] ?? "").trim(),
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
      const qLines: string[] = [];
      while (i < lines.length) {
        const m = BLOCKQUOTE_RE.exec(lines[i]);
        if (!m) break;
        qLines.push(m[1]);
        i++;
      }
      blocks.push({ type: "blockquote", blocks: parseBlocks(qLines.join("\n")) });
      continue;
    }

    if (isTableStart(lines, i)) {
      const headers = splitTableRow(lines[i]);
      const alignments = parseAlignments(lines[i + 1]);
      i += 2;
      const rows: string[][] = [];
      while (i < lines.length && lines[i].trim() && lines[i].includes("|")) {
        rows.push(splitTableRow(lines[i]));
        i++;
      }
      blocks.push({ type: "table", headers, alignments, rows });
      continue;
    }

    const ulMatch = UL_ITEM_RE.exec(line);
    const olMatch = ulMatch ? null : OL_ITEM_RE.exec(line);
    if (ulMatch || olMatch) {
      const ordered = Boolean(olMatch);
      const start = olMatch ? Number(olMatch[2]) : 1;
      const items: ListItemNode[] = [];
      while (i < lines.length) {
        const cur = lines[i];
        const m = ordered ? OL_ITEM_RE.exec(cur) : UL_ITEM_RE.exec(cur);
        if (!m) break;
        let body = m[3];
        let checked: boolean | null = null;
        const task = TASK_RE.exec(body);
        if (task) {
          checked = task[1].toLowerCase() === "x";
          body = task[2];
        }
        items.push({ checked, text: body });
        i++;
      }
      blocks.push({ type: "list", ordered, start, items });
      continue;
    }

    const pLines: string[] = [];
    while (i < lines.length && !isBlockBoundary(lines, i)) {
      pLines.push(lines[i]);
      i++;
    }
    if (pLines.length > 0) {
      blocks.push({ type: "paragraph", lines: pLines });
    } else {
      i++;
    }
  }

  return blocks;
}

function renderInline(text: string, keyPrefix: string): React.ReactNode[] {
  const nodes: React.ReactNode[] = [];
  const tokenRe =
    /(`[^`\n]+`|\*\*[^*\n]+?\*\*|__[^_\n]+?__|~~[^~\n]+?~~|\*[^*\n]+?\*|\[([^\]]+)\]\(([^)\s]+)\)|(https?:\/\/[^\s<>()]+))/g;
  let lastIdx = 0;
  let match: RegExpExecArray | null;
  let k = 0;

  while ((match = tokenRe.exec(text)) !== null) {
    if (match.index > lastIdx) {
      nodes.push(text.slice(lastIdx, match.index));
    }
    const token = match[0];
    const key = `${keyPrefix}-${k++}`;
    if (token.startsWith("`") && token.endsWith("`")) {
      nodes.push(
        <code key={key} className="md-inline-code">
          {token.slice(1, -1)}
        </code>
      );
    } else if (
      (token.startsWith("**") && token.endsWith("**")) ||
      (token.startsWith("__") && token.endsWith("__"))
    ) {
      nodes.push(<strong key={key}>{renderInline(token.slice(2, -2), key)}</strong>);
    } else if (token.startsWith("~~") && token.endsWith("~~")) {
      nodes.push(<del key={key}>{renderInline(token.slice(2, -2), key)}</del>);
    } else if (token.startsWith("*") && token.endsWith("*")) {
      nodes.push(<em key={key}>{renderInline(token.slice(1, -1), key)}</em>);
    } else if (match[2] !== undefined && match[3] !== undefined) {
      const safe = isSafeHref(match[3]);
      if (safe) {
        nodes.push(
          <a
            key={key}
            href={safe}
            className="md-link"
            onClick={(e) => {
              if (safe.startsWith("http://") || safe.startsWith("https://")) {
                e.preventDefault();
                void desktopApi.openExternalUrl(safe);
              }
            }}
          >
            {match[2]}
          </a>
        );
      } else {
        nodes.push(match[2]);
      }
    } else if (match[4]) {
      const safe = isSafeHref(match[4]);
      if (safe) {
        nodes.push(
          <a
            key={key}
            href={safe}
            className="md-link"
            onClick={(e) => {
              if (safe.startsWith("http://") || safe.startsWith("https://")) {
                e.preventDefault();
                void desktopApi.openExternalUrl(safe);
              }
            }}
          >
            {match[4]}
          </a>
        );
      } else {
        nodes.push(match[4]);
      }
    }
    lastIdx = match.index + token.length;
  }

  if (lastIdx < text.length) {
    nodes.push(text.slice(lastIdx));
  }
  return nodes;
}

const CodeFenceBlock: React.FC<{ lang: string; code: string }> = ({ lang, code }) => {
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
          {copied ? (
            <>
              <CheckIcon size={12} /> Copied
            </>
          ) : (
            <>
              <CopyIcon size={12} /> Copy
            </>
          )}
        </button>
      </div>
      <pre className="md-pre">
        <code>{code}</code>
      </pre>
    </div>
  );
};

function renderBlocks(blocks: BlockNode[], prefix: string): React.ReactNode {
  return blocks.map((block, idx) => {
    const key = `${prefix}-${idx}`;
    switch (block.type) {
      case "heading": {
        const level = Math.min(6, Math.max(1, block.level));
        const Tag = `h${level}` as "h1" | "h2" | "h3" | "h4" | "h5" | "h6";
        return (
          <Tag key={key} className={`md-h md-h${level}`}>
            {renderInline(block.text, key)}
          </Tag>
        );
      }
      case "code":
        return <CodeFenceBlock key={key} lang={block.lang} code={block.code} />;
      case "hr":
        return <hr key={key} className="md-hr" />;
      case "blockquote":
        return (
          <blockquote key={key} className="md-blockquote">
            {renderBlocks(block.blocks, key)}
          </blockquote>
        );
      case "list": {
        const ListTag = block.ordered ? "ol" : "ul";
        return (
          <ListTag
            key={key}
            className={`md-list ${block.ordered ? "ordered" : "unordered"}`}
            start={block.ordered ? block.start : undefined}
          >
            {block.items.map((item, i) => (
              <li key={`${key}-li-${i}`} className="md-li">
                {item.checked !== null && (
                  <span
                    className={`md-task-box ${item.checked ? "checked" : ""}`}
                    aria-hidden="true"
                  >
                    {item.checked ? "✓" : ""}
                  </span>
                )}
                <span>{renderInline(item.text, `${key}-li-${i}`)}</span>
              </li>
            ))}
          </ListTag>
        );
      }
      case "table":
        return (
          <div key={key} className="md-table-wrap">
            <table className="md-table">
              <thead>
                <tr>
                  {block.headers.map((h, ci) => (
                    <th key={ci} style={{ textAlign: block.alignments[ci] ?? "left" }}>
                      {renderInline(h, `${key}-th-${ci}`)}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {block.rows.map((row, ri) => (
                  <tr key={ri}>
                    {row.map((cell, ci) => (
                      <td key={ci} style={{ textAlign: block.alignments[ci] ?? "left" }}>
                        {renderInline(cell, `${key}-td-${ri}-${ci}`)}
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
          <p key={key} className="md-p">
            {block.lines.map((line, li) => (
              <React.Fragment key={li}>
                {li > 0 && <br />}
                {renderInline(line, `${key}-p-${li}`)}
              </React.Fragment>
            ))}
          </p>
        );
    }
  });
}

export const ChatMarkdown: React.FC<ChatMarkdownProps> = React.memo(({ content }) => {
  const blocks = useMemo(() => parseBlocks(content), [content]);
  return <div className="chat-markdown">{renderBlocks(blocks, "md")}</div>;
});

ChatMarkdown.displayName = "ChatMarkdown";
