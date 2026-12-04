import React from "react";

const RUST_KEYWORDS = new Set([
  "as",
  "async",
  "await",
  "continue",
  "else",
  "enum",
  "fn",
  "for",
  "if",
  "impl",
  "in",
  "label",
  "let",
  "match",
  "mut",
  "node",
  "on",
  "pub",
  "return",
  "self",
  "struct",
  "trait",
  "use",
]);

/** Tiny single-line Rust highlighter (keywords, types, macros, strings, `//` comments). */
export function highlightRust(code: string): React.ReactNode[] {
  const out: React.ReactNode[] = [];
  const commentAt = code.indexOf("//");
  const body = commentAt >= 0 ? code.slice(0, commentAt) : code;
  const tokenRe =
    /("(?:[^"\\]|\\.)*")|([A-Za-z_][A-Za-z0-9_]*!)|([A-Za-z_][A-Za-z0-9_]*)|(=>|->|::|[[\](){},=:&?<>@])|(\s+)|(.)/g;
  let m: RegExpExecArray | null;
  let key = 0;
  while ((m = tokenRe.exec(body)) !== null) {
    const [tok, str, mac, ident, punct] = m;
    if (str) out.push(<span key={key++} className="im-str">{tok}</span>);
    else if (mac) out.push(<span key={key++} className="im-mac">{tok}</span>);
    else if (ident) {
      const cls = RUST_KEYWORDS.has(ident) ? "im-kw" : /^[A-Z]/.test(ident) ? "im-type" : "im-id";
      out.push(<span key={key++} className={cls}>{tok}</span>);
    } else if (punct) out.push(<span key={key++} className="im-punct">{tok}</span>);
    else out.push(<React.Fragment key={key++}>{tok}</React.Fragment>);
  }
  if (commentAt >= 0) out.push(<span key={key++} className="im-comment">{code.slice(commentAt)}</span>);
  return out;
}
