import React from "react";
import { parseInlineCodeSegments } from "./studioPolish";

interface InlineCodeTextProps {
  text: string;
  codeClassName?: string;
}

/** Renders prose with inline `` `identifier` `` spans styled as compact `<code>` chips. */
export const InlineCodeText: React.FC<InlineCodeTextProps> = React.memo(
  ({ text, codeClassName = "anvil-inline-code" }) => {
    const segments = parseInlineCodeSegments(text);
    return (
      <>
        {segments.map((seg, idx) =>
          seg.kind === "code" ? (
            <code key={idx} className={codeClassName}>
              {seg.value}
            </code>
          ) : (
            <React.Fragment key={idx}>{seg.value}</React.Fragment>
          )
        )}
      </>
    );
  }
);
InlineCodeText.displayName = "InlineCodeText";
