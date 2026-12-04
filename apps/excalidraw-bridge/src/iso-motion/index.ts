// iso-motion: descriptive animation components for the anvil-iso engine.
//
// Self-contained: depends on React only, and talks to the app through `IsoMotionHost`.
// See README.md in this folder.

export * from "./types";
export * from "./timeline";
export * from "./authoring";
export { cameraAt } from "./camera";
export { resolveTarget, elementRect } from "./targets";
export {
  useIsoMotion,
  MotionStore,
  calloutLineKey,
  type MotionFrame,
  type FrameCallout,
  type FrameLeader,
  type FrameLabel,
  type FrameFlow,
  type FrameRailStep,
  FLOW_COLOR,
  type MotionControl,
  type MotionStatus,
  type UseIsoMotionOptions,
} from "./director";
export {
  IsoMotionOverlay,
  Callout,
  ChapterCard,
  chapterKicker,
  Flow,
  FlowLabel,
  FocusRing,
  Headline,
  Leader,
  PartLabel,
  Pointer,
  RevealWords,
  Ripple,
  Spotlight,
  StageRail,
  Subtitle,
  TitleCard,
  leaderPath,
  LEADER_COLOR,
} from "./components";
export { highlightRust } from "./highlight";
