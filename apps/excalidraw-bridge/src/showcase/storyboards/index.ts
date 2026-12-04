import { CONVEYOR_SPLIT } from "./conveyorSplit";
import { HARNESS_EXPLAINER } from "./harnessExplainer";
import type { StudioStoryboard } from "./types";
import { VISUAL_FACTORY } from "./visualFactory";

export type { StoryboardConveyorTiming, StudioStoryboard } from "./types";

export const STORYBOARDS: Record<string, StudioStoryboard> = {
  explainer: HARNESS_EXPLAINER,
  promo: VISUAL_FACTORY,
  conveyor: CONVEYOR_SPLIT,
};

/** `?showcase&cut=conveyor` or `?showcase&cut=promo` picks a storyboard by id; default is `explainer`. */
export function pickStoryboard(cut: string | null | undefined): StudioStoryboard {
  return (cut && STORYBOARDS[cut]) || HARNESS_EXPLAINER;
}
