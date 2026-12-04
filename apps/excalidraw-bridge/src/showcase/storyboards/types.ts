import type { MotionSpec } from "../../iso-motion";

export interface StoryboardConveyorTiming {
  /** Constant conveyor travel speed in iso cells per script second. */
  beltCellsPerSec: number;
  /** Pause duration in destination `in` dock before sliding into the factory. */
  dockHoldSec: number;
  /** Duration of smooth slide from `in` dock into factory housing threshold. */
  entrySec: number;
  /** Additional stagger per batch slot when multiple clauses land on the same script tick. */
  burstStaggerSec: number;
}

/** A motion spec plus the studio recording it plays over. */
export interface StudioStoryboard {
  spec: MotionSpec;
  recordingUrl: string;
  conveyor?: StoryboardConveyorTiming;
}
