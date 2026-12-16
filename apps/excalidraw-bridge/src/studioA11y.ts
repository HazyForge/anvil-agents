export const FOCUSABLE_SELECTOR = [
  "a[href]",
  "button:not([disabled])",
  "input:not([disabled])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  '[tabindex]:not([tabindex="-1"])',
].join(", ");

export function isElementFocusable(el: HTMLElement | null | undefined): el is HTMLElement {
  if (!el) return false;
  if ("isConnected" in el && !el.isConnected) return false;
  if (typeof document !== "undefined") {
    if (el === document.body || el === document.documentElement) return false;
  }
  if ((el as HTMLButtonElement).disabled) return false;
  if (el.getAttribute?.("aria-hidden") === "true") return false;
  if (typeof el.tabIndex === "number" && el.tabIndex < 0) return false;
  if (typeof el.getClientRects === "function") {
    const rects = el.getClientRects();
    if (rects && rects.length === 0) return false;
  }
  return true;
}

export function getFocusableElements(container: HTMLElement): HTMLElement[] {
  const candidates = Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR));
  return candidates.filter((el) => isElementFocusable(el));
}

export function getNextTrappedFocusTarget(
  focusables: readonly HTMLElement[],
  activeElement: Element | null,
  shiftKey: boolean
): HTMLElement | null {
  if (focusables.length === 0) return null;
  if (focusables.length === 1) return focusables[0];

  const currentIdx = activeElement ? focusables.indexOf(activeElement as HTMLElement) : -1;
  if (currentIdx === -1) {
    return shiftKey ? focusables[focusables.length - 1] : focusables[0];
  }
  if (shiftKey) {
    return focusables[(currentIdx - 1 + focusables.length) % focusables.length];
  }
  return focusables[(currentIdx + 1) % focusables.length];
}

export function resolveFocusRestoreTarget(
  previous: HTMLElement | null | undefined,
  fallback: HTMLElement | null | undefined,
  isEligible: (el: HTMLElement | null | undefined) => el is HTMLElement = isElementFocusable
): HTMLElement | null {
  if (isEligible(previous)) return previous;
  if (isEligible(fallback)) return fallback;
  return null;
}
