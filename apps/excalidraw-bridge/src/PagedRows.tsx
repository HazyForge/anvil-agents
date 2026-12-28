import React, { useState } from "react";

interface PagedRowsProps<T> {
  items: readonly T[];
  pageSize: number;
  /** Plural noun for the count line, e.g. "log entries". */
  noun: string;
  children: (item: T, index: number) => React.ReactNode;
}

/** Renders the first page of a long list, always saying how much of it is showing. */
export function PagedRows<T>({ items, pageSize, noun, children }: PagedRowsProps<T>) {
  const [limit, setLimit] = useState(pageSize);
  const shown = Math.min(limit, items.length);
  const next = Math.min(pageSize, items.length - shown);
  return (
    <>
      {items.slice(0, shown).map(children)}
      {items.length > pageSize && (
        <div className="paged-rows-footer">
          <span>
            Showing {shown} of {items.length} {noun}
          </span>
          {next > 0 && (
            <button type="button" className="mini-btn" onClick={() => setLimit(shown + pageSize)}>
              Show {next} more
            </button>
          )}
          {next > 0 && items.length - shown > next && (
            <button type="button" className="mini-btn" onClick={() => setLimit(items.length)}>
              Show all
            </button>
          )}
          {next === 0 && (
            <button type="button" className="mini-btn" onClick={() => setLimit(pageSize)}>
              Show less
            </button>
          )}
        </div>
      )}
    </>
  );
}
