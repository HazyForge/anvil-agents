import React from "react";
import { ChatMarkdown as SharedChatMarkdown, parseBlocks, renderInline } from "@anvil/ui";

export { parseBlocks, renderInline };

export const ChatMarkdown: React.FC<{ content: string }> = React.memo(({ content }) => (
  <SharedChatMarkdown content={content} variant="studio" />
));

ChatMarkdown.displayName = "ChatMarkdown";
