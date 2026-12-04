import type { Target } from "../iso-motion";

// Iso Studio DOM the storyboards point at. Keeping the selectors here keeps them out of the
// iso-motion library and in one place if the studio layout changes.

/** Text slot for the chat composer input. */
export const COMPOSER = "composer";

export const SEND_BUTTON: Target = {
  kind: "dom",
  selector: ".chat-composer button[type=submit]",
  fx: 0.55,
  fy: 0.6,
};

export const SLIDER: Target = { kind: "rangeThumb", selector: ".timeline-slider" };

export const DOCK = ".timeline-dock";

/** A chat bubble by its transcript id: `m1` (user message 1), `a2` (assistant reply 2), …  */
export const bubble = (chatId: string, fx = 0, fy = 0.5): Target => ({
  kind: "dom",
  selector: `.chat-messages .chat-row[data-chat="${chatId}"] .chat-bubble`,
  fx,
  fy,
});

export const bubbleSelector = (chatId: string) => `.chat-messages .chat-row[data-chat="${chatId}"] .chat-bubble`;
