import React, { useState } from "react";
import { ChatMarkdown as SharedChatMarkdown } from "@anvil/ui";
import { desktopApi } from "../ipc";
import { CheckIcon, CopyIcon } from "./AnvilIcon";

const DesktopCodeFence: React.FC<{ lang: string; code: string }> = ({ lang, code }) => {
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

export const ChatMarkdown: React.FC<{ content: string }> = React.memo(({ content }) => (
  <SharedChatMarkdown
    content={content}
    variant="desktop"
    onOpenExternal={(href) => void desktopApi.openExternalUrl(href)}
    renderCodeBlock={(lang, code, key) => <DesktopCodeFence key={key} lang={lang} code={code} />}
  />
));

ChatMarkdown.displayName = "ChatMarkdown";
