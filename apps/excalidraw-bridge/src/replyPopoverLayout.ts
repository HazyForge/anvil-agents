export interface ReplyPopoverBounds {
  /** CSS `bottom` inside the canvas pane. */
  bottom: number;
  maxHeight: number;
}

const GAP = 10;
/** Room for the header, one scrolling line, and the reply box. */
const MIN_HEIGHT = 150;

/**
 * Fits the reply popover between whatever covers the top of the canvas pane and the Mats/zoom
 * controls at its bottom. All inputs are viewport Y coordinates. On panes too short for both,
 * staying inside the pane (header and close button reachable) wins over clearing the controls.
 */
export function computeReplyPopoverBounds({
  paneTop,
  paneBottom,
  overlayTopBottom,
  controlsTop,
}: {
  paneTop: number;
  paneBottom: number;
  /** Bottom edge of an overlay across the pane's top (Live Iso HUD), if any. */
  overlayTopBottom: number | null;
  controlsTop: number | null;
}): ReplyPopoverBounds {
  const top = Math.max(paneTop, overlayTopBottom ?? paneTop) + GAP;
  const lowest = paneBottom - GAP;
  const clear = Math.min(lowest, (controlsTop ?? paneBottom) - GAP);
  const bottomEdge = Math.max(clear, Math.min(lowest, top + MIN_HEIGHT));
  return {
    bottom: Math.round(paneBottom - bottomEdge),
    maxHeight: Math.max(0, Math.floor(bottomEdge - top)),
  };
}
