import {
  codeSection,
  composeBeats,
  linked,
  nodeAt as node,
  sequence,
  spotDom,
  spotNode as lit,
  type Beat,
  type BeatPlan,
  type CalloutLine,
  type MotionSpec,
} from "../../iso-motion";
import { COMPOSER, DOCK, SEND_BUTTON, SLIDER, bubble, bubbleSelector } from "../studioTargets";
import type { StudioStoryboard } from "./types";

/**
 * "How the harness works" explainer (~69s), the default `?showcase` cut.
 *
 * Follows one chat message through the genuine `real-full-lifecycle` recording. A chapter card
 * ("Step 3 of 7") opens each new part of the pipeline; the camera, spotlight and stage rail move
 * under it, so the part is framed and lit when the card lifts. Every part beat then runs the same
 * way so it is easy to follow:
 *   1. a spotlight introduces the part, and the stage rail shows where the system is;
 *   2. pink flow arrows show what moves between parts, and between the chat box and the parts;
 *   3. a card names the part and pairs the harness Rust that does the work with the anvil-iso
 *      Rust that draws it (quoted from the crates, trimmed with `…`, plain-English comments).
 * It shows only this application; outside references are added in post-production.
 */

// Recorded event indices used below (list them with
// `node scripts/recording-events.mjs public/recordings/real-full-lifecycle.json`):
//   0 m1 stored · 1 burst flushed · 9 burst categorized · 10 clause → ? lane
//   16/18 clarify question a2 queued / delivered unchanged (1 item, no composer call)
//   19 m3 stored · 20 m4 stored · 21 burst flushed · 29 categorized · 30–35 six clauses routed
//   36 project "pulsecheck" placed · 53/56 wi-1 / wi-2 queued · 61 wi-1 active (Codex)
//   80 m5 stored mid-build · 125–131 six updates queued · 144 composed reply a6 delivered
//   157 project "notes-cli" placed · 171/177/188 files edited · 223 wi-1 done · 363 end

const { beats: B, end: DURATION } = sequence([
  ["intro", 3.6],
  ["chHistory", 2.6],
  ["history", 5.0],
  ["chCategorizer", 2.4],
  ["categorizer", 4.8],
  ["chLanes", 2.4],
  ["lanes", 5.6],
  ["burst", 5.4],
  ["chProject", 2.4],
  ["project", 5.4],
  ["chBuilder", 2.4],
  ["builder", 5.4],
  ["chOutbound", 2.4],
  ["outbound", 5.2],
  ["files", 5.0],
  ["replay", 4.6],
  ["title", 4.4],
]);
const { intro, history, categorizer, lanes, burst, project, builder, outbound, files, replay, title } = B;
const { chHistory, chCategorizer, chLanes, chProject, chBuilder, chOutbound } = B;

// The parts one message passes through, in order: the chapter cards and the end card show them.
const PIPELINE = [
  { name: "History stack", verb: "saves" },
  { name: "Burst crate", verb: "waits" },
  { name: "Categorizer", verb: "labels" },
  { name: "Lanes", verb: "route" },
  { name: "Project stack", verb: "queues" },
  { name: "Builder", verb: "codes" },
  { name: "Outbound bus", verb: "replies" },
];

const chapter = (beat: Beat, focus: number | number[], sub: string): BeatPlan => ({
  beat,
  chapter: { steps: PIPELINE, focus, sub },
});

// Beat-relative times for a part that follows a chapter card (its wipe-out takes the last 0.45s).
const UNDER_CARD = -0.9; // spotlight and stage rail switch while the card still covers the stage
const AS_CARD_LIFTS = -0.45; // the camera lands as the card starts to lift

// Code cards pair the harness code that does the work with the anvil-iso code that draws it.
const harness = (file: string, lines: (string | CalloutLine)[]) =>
  codeSection({ label: "The harness", file, accent: "#fb923c" }, lines);
const picture = (file: string, lines: (string | CalloutLine)[]) =>
  codeSection({ label: "How it's drawn", file, accent: "#a78bfa" }, lines);

const litBubble = (chatId: string) => spotDom(bubbleSelector(chatId));

// Parts as the iso picture places them (fractions inside each node's footprint).
const STACK = node("project:0", 0.76, 0.17); // pulsecheck's stacked requests
const FLOOR = node("project:0", 0.9, 0.37); // pulsecheck's purple floor
const CODEX = node("project:0", 0.15, 0.54); // the Codex builder bay
const LLM = node("belt", 0.62, 0.42); // categorizer on the burst belt
const BUS = node("outbound_bus", 0.5, 0.42);

// ---------------------------------------------------------------------------------------------
// Beats (times inside each plan are seconds after that beat starts)
// ---------------------------------------------------------------------------------------------

const beats = composeBeats(
  [
    {
      beat: intro,
      events: [
        [0, 0],
        [2.75, 0],
        [2.76, 1], // m1 sent → history stack + burst crate
      ],
      text: [{ slot: COMPOSER, text: { event: 0 }, start: 0.5, end: 2.3, sendAt: 2.75, mode: "type", submit: SEND_BUTTON }],
      camera: { at: 0, move: 0, target: { kind: "fit", zoomMul: 0.97 }, drift: 0.014 },
      captions: [{ at: 0.2, kicker: "How an agent harness works", text: "Follow one chat message through the harness." }],
      rail: [{ at: 0.3, active: ["chat"] }],
      pointer: [
        { t: 1.6, at: { kind: "canvas", fx: 0.92, fy: 0.78 }, opacity: 0 },
        { t: 1.8, at: { kind: "canvas", fx: 0.94, fy: 0.8 }, opacity: 1 },
        { t: 2.6, at: SEND_BUTTON, opacity: 1 },
        { t: 2.95, at: SEND_BUTTON, opacity: 1 },
        { t: 3.2, at: SEND_BUTTON, opacity: 0 },
      ],
      clicks: [2.7],
    },

    chapter(chHistory, [0, 1], "Every message is saved, then waits for more."),

    {
      beat: history,
      camera: { at: AS_CARD_LIFTS, move: 1.3, target: { kind: "node", node: "history", zoom: 1.12, fx: 0.63, fy: 0.56 }, drift: 0.01 },
      captions: [
        { at: 0.15, text: "Your message is saved in the history stack first, while waiting in the attached burst crate in case you send more." },
      ],
      spotlight: [{ at: UNDER_CARD, focus: [lit("history"), litBubble("m1")] }],
      rail: [{ at: UNDER_CARD, active: ["history", "crate"] }],
      flows: [
        { at: 0.15, from: bubble("m1"), to: node("history", 0.72, 0.32), label: "m1 saved" },
        { at: 0.45, from: bubble("m1"), to: node("history", 0.22, 0.48), label: "m1 waits", bend: -0.12 },
      ],
      card: {
        id: "history",
        kicker: "History stack + burst crate",
        title: "Save every message, then wait for more",
        sections: [
          harness("anvil-messages/src/ingress.rs", [
            "// MessageIngress::ingest, for every message:",
            linked("let stored = self.store.append(message).await?;", node("history", 0.72, 0.32), "History stack"),
            linked("self.burst.push(stored.clone())?;", node("history", 0.22, 0.48), "Burst crate"),
          ]),
          picture("anvil-iso/src/rules.rs", [
            "on MessageStored => [",
            '    StackZ(HistoryStack, Message, label = "m{seq}"),',
            '    FillCrate(BurstCrate, Message, label = "m{seq}"),',
            "],",
          ]),
        ],
      },
    },

    chapter(chCategorizer, 2, "An AI labels what you asked for."),

    {
      beat: categorizer,
      events: [
        [0.3, 1],
        [2.0, 10], // flush → belt → categorizer → clauses
      ],
      camera: { at: AS_CARD_LIFTS, move: 1.1, target: { kind: "node", node: "belt", zoom: 1.18, fx: 0.72, fy: 0.5 }, drift: 0.01 },
      captions: [{ at: 0.15, text: "Sealed bursts leave the history stack along the belt into an AI model that cuts and labels each clause." }],
      spotlight: [{ at: UNDER_CARD, focus: [lit("history"), lit("belt")] }],
      rail: [
        { at: UNDER_CARD, active: ["crate", "cat"] },
        { at: 1.6, active: ["cat"] },
      ],
      flows: [{ at: 0.3, from: node("history", 0.85, 0.5), to: LLM, label: "burst B1" }],
      card: {
        id: "categorizer",
        kicker: "Categorizer",
        title: "An AI labels what each clause asks for",
        sections: [
          harness("anvil-categorizer/src/types/clause.rs", [
            "// one label per clause",
            linked("pub enum ClauseIntent {", LLM, "Categorizer (AI)"),
            "    NewWork, Steer, Amend, Cancel,",
            "    Question, StatusCheck, Fluff,",
            "}",
          ]),
          picture("anvil-iso/src/rules.rs", [
            "on BurstCategorized => [",
            '    PulseLlm(Categorizer, LlmGem, label = "{clauses}c"),',
            "],",
          ]),
        ],
      },
    },

    chapter(chLanes, 3, "Plain code decides where each clause goes."),

    {
      beat: lanes,
      events: [
        [0.3, 10],
        [0.7, 11], // clause tray → ? lane
        [1.8, 11],
        [2.8, 19], // clarifying question a2 delivered straight to chat
      ],
      camera: { at: AS_CARD_LIFTS, move: 1.2, target: { kind: "node", node: "lane_unsure", zoom: 1.05, fx: 0.64, fy: 0.62 }, drift: 0.008 },
      captions: [
        { at: 0.15, text: "Then plain code, not AI, sends each clause down a lane." },
        { at: 2.75, text: "No project was named, so it lands in the ? lane, and the harness asks you." },
      ],
      spotlight: [
        { at: UNDER_CARD, focus: [lit("lane_unsure"), lit("lane_q"), lit("fluff_bin")] },
        { at: 2.8, focus: [lit("lane_unsure"), litBubble("a2")] },
      ],
      rail: [
        { at: UNDER_CARD, active: ["lanes"] },
        { at: 2.8, active: ["bus", "chat"] },
      ],
      flows: [{ at: 2.9, from: node("lane_unsure"), to: bubble("a2"), label: "a2 asks you", bend: 0.2 }],
      card: {
        id: "lanes",
        kicker: "Lanes",
        title: "Plain code picks the lane. No guessing.",
        sections: [
          harness("anvil-categorizer/src/pipeline.rs", [
            "// route_clause: not sure? ask the user",
            "if clause.confidence == ClauseConfidence::Ambiguous {",
            linked("    return Ok(vec![RouteAction::RoutedUnsure { … }]);", node("lane_unsure"), "? lane: ask you"),
            "}",
            "if clause.intent == ClauseIntent::Fluff {",
            linked("    return Ok(vec![RouteAction::DroppedFluff { … }]);", node("fluff_bin"), "Fluff bin"),
            "}",
            linked("ClauseSubject::General =>", node("lane_q"), "Q lane: general questions"),
            "    Ok(vec![RouteAction::RoutedGeneral { … }]),",
          ]),
          picture("anvil-iso/src/rules.rs", [
            "on ClauseRouted => [",
            '    EmitClauseTray(ClauseTray, TrayProject, label = "{lane}"),',
            "],",
          ]),
        ],
      },
    },

    {
      beat: burst,
      events: [
        [1.7, 19],
        [1.71, 20], // m3 sent
        [2.4, 20],
        [2.41, 21], // m4 sent a second later
        [3.0, 21],
        [4.6, 30], // quiet window closes → one burst → categorized
      ],
      text: [
        { slot: COMPOSER, text: { event: 19 }, start: 0.3, end: 1.4, sendAt: 1.7, mode: "type", submit: SEND_BUTTON },
        { slot: COMPOSER, text: { event: 20 }, start: 2.0, end: 2.0, sendAt: 2.4, mode: "paste", submit: SEND_BUTTON },
      ],
      camera: { move: 1.2, target: { kind: "node", node: "history", zoom: 1.16, fx: 0.7, fy: 0.45 }, drift: 0.01 },
      captions: [
        { at: 0.15, text: "You answer, then change your mind a second later." },
        { at: 2.85, text: "The attached crate waits for a pause, then cuts both messages together onto the belt as one burst." },
      ],
      spotlight: [
        { at: 0.1, focus: [lit("history"), litBubble("m3"), litBubble("m4")] },
        { at: 3.3, focus: [lit("history"), lit("belt")] },
      ],
      rail: [
        { at: 0.1, active: ["chat"] },
        { at: 1.8, active: ["crate"] },
        { at: 3.4, active: ["cat"] },
      ],
      flows: [
        { at: 1.8, from: bubble("m3"), to: node("history", 0.22, 0.48), label: "m3" },
        { at: 2.5, from: bubble("m4"), to: node("history", 0.22, 0.48), label: "m4", bend: -0.1 },
        { at: 3.4, from: node("history", 0.85, 0.5), to: LLM, label: "B2 = m3 + m4" },
      ],
      card: {
        id: "burst",
        kicker: "Burst crate",
        title: "Waits until you stop typing",
        sections: [
          harness("anvil-messages/src/burst.rs", [
            "pub struct BurstConfig {",
            linked("    pub quiet_window: Duration,  // close after a pause", node("history", 0.22, 0.48), "Burst crate"),
            "    pub max_window: Duration,    // …or after this long",
            "    pub max_messages: usize,     // …or this many",
            "}",
          ]),
          picture("anvil-iso/src/rules.rs", [
            "on BurstFlushed => [",
            "    SlideOnBelt(BurstBelt, Bundle,",
            linked('        label = "B{burst_seq} (m{first}..m{last})"),', node("belt", 0.08, 0.45), "Burst belt", "below"),
            "],",
          ]),
        ],
      },
    },

    chapter(chProject, 4, "Each project keeps its own to-do stack."),

    {
      beat: project,
      // pulsecheck's floor is placed by this beat's events, so the camera can only find it in-beat.
      events: [
        [0.2, 30],
        [3.2, 57], // six clauses → pulsecheck floor → wi-1 / wi-2 stacked
      ],
      camera: { at: 1.2, move: 1.4, target: { kind: "node", node: "project:0", zoom: 1.3, fx: 0.7, fy: 0.5 }, drift: 0.01 },
      captions: [
        { at: 0.15, text: "The AI cuts that burst into six clauses. One registers a new project: pulsecheck." },
        { at: 2.75, text: "Each project gets its own floor and to-do stack. Tasks wait their turn." },
      ],
      spotlight: [{ at: UNDER_CARD, focus: [lit("project:0"), lit("belt")] }],
      rail: [{ at: UNDER_CARD, active: ["lanes", "project"] }],
      flows: [{ at: 0.3, from: LLM, to: FLOOR, label: "6 clauses" }],
      card: {
        id: "project",
        kicker: "Project floor",
        title: "One to-do stack per project",
        sections: [
          harness("anvil-projects/src/types/stack.rs", [
            "pub struct ProjectStack {",
            linked("    pub active: Option<WorkItem>,  // one task at a time", STACK, "To-do stack"),
            "    pub queued: Vec<WorkItem>,     // the rest wait in line",
            "    …",
            "}",
          ]),
          picture("anvil-iso/src/rules.rs", [
            "on ProjectUpserted => [",
            linked('    PlaceFloor(ProjectFloor, FloorPurple, label = "{name}"),', FLOOR, "pulsecheck's floor", "below"),
            "],",
            "on WorkQueued => [",
            '    StackZ(ProjectStack, Request, label = "{work_id}: {title}"),',
            "],",
          ]),
        ],
      },
    },

    chapter(chBuilder, 5, "A coding agent does the work."),

    {
      beat: builder,
      events: [
        [0.2, 57],
        [2.2, 80], // wi-1 goes to Codex
        [2.6, 80],
        [2.61, 81], // m5 sent mid-build
        [5.0, 100],
      ],
      text: [{ slot: COMPOSER, text: { event: 80 }, start: 2.25, end: 2.25, sendAt: 2.6, mode: "paste", submit: SEND_BUTTON }],
      camera: { at: AS_CARD_LIFTS, move: 1.0, target: { kind: "node", node: "project:0", zoom: 1.42, fx: 0.68, fy: 0.5 }, drift: 0.008 },
      captions: [
        { at: 0.15, text: "The top task goes to a coding agent, working in the project's own git repo." },
        { at: 2.6, text: "You can keep chatting while it builds." },
      ],
      spotlight: [
        { at: UNDER_CARD, focus: [lit("project:0")] },
        { at: 2.6, focus: [lit("project:0"), litBubble("m5")] },
      ],
      rail: [
        { at: UNDER_CARD, active: ["builder"] },
        { at: 2.6, active: ["chat", "builder"] },
      ],
      flows: [
        { at: 0.4, from: STACK, to: CODEX, label: "wi-1 → Codex", bend: 0.12 },
        { at: 2.7, from: bubble("m5"), to: STACK, label: "m5", bend: -0.12 },
      ],
      card: {
        id: "builder",
        kicker: "Builder",
        title: "Any coding agent, same controls",
        sections: [
          harness("anvil-workers/src/ports.rs", [
            "// codex, claude, pi or opencode",
            linked("async fn dispatch(&self, project_id: &ProjectId,", CODEX, "Builder (Codex)", "left"),
            "    mode: DispatchMode, message: &str) -> Result<String>;",
            "// mode: prompt, follow_up or steer",
            "async fn abort(&self, project_id: &ProjectId) -> Result<()>;",
          ]),
          picture("anvil-iso/src/rules.rs", [
            "on WorkActivated => [",
            "    ActivateAgent(ProjectAgent, InProgress,",
            '        label = "{work_id} active"),',
            "],",
          ]),
        ],
      },
    },

    chapter(chOutbound, 6, "Updates are batched into one clear reply."),

    {
      beat: outbound,
      events: [
        [0.2, 100],
        [2.6, 145], // six updates → one composed reply a6
      ],
      camera: { at: AS_CARD_LIFTS, move: 1.2, target: { kind: "node", node: "outbound_bus", zoom: 1.18, fx: 0.68, fy: 0.36 }, drift: 0.01 },
      captions: [
        { at: 0.15, text: "Status updates queue up on the outbound chat bus." },
        { at: 2.6, text: "Six updates, one AI call, one clear reply." },
      ],
      spotlight: [
        { at: UNDER_CARD, focus: [lit("outbound_bus"), lit("project:0")] },
        { at: 2.6, focus: [lit("outbound_bus"), litBubble("a6")] },
      ],
      rail: [
        { at: UNDER_CARD, active: ["bus"] },
        { at: 2.6, active: ["bus", "chat"] },
      ],
      flows: [
        { at: 0.3, from: node("project:0", 0.5, 0.2), to: BUS, label: "6 updates" },
        { at: 2.6, from: node("outbound_bus", 0.85, 0.35), to: bubble("a6", 0, 0.1), label: "1 reply", bend: -0.12 },
      ],
      card: {
        id: "outbound",
        kicker: "Outbound chat bus",
        title: "Batches updates so the chat stays readable",
        sections: [
          harness("anvil-categorizer/src/outbound.rs", [
            linked("if group.len() == 1 {", BUS, "Outbound chat bus"),
            "    // one update: send it as-is, no AI call",
            "    deliver_single_unchanged(…).await;",
            "    continue;",
            "}",
            "// 2+ updates: ONE AI call merges them",
            "c.compose_with_events(&group, &history_tail, …)",
          ]),
          picture("anvil-iso/src/scene.rs", [
            "VizEvent::OutboundQueued { item, .. } => {",
            "    … self.outbound_pending.push(item);",
            "}",
          ]),
        ],
      },
    },

    {
      beat: files,
      events: [
        [0.2, 145],
        [3.2, 231], // files edited · notes-cli floor · wi-1 done
      ],
      camera: { at: 1.3, move: 1.3, target: { kind: "node", node: "project:1", zoom: 0.85, fx: 0.5, fy: 0.55 }, drift: 0.008 },
      captions: [
        { at: 0.15, text: "Every file a builder changes shows up as a block." },
        { at: 2.6, text: "A second project, notes-cli, lands on its own floor. Projects never share a to-do stack." },
      ],
      spotlight: [{ at: 0.1, focus: [lit("fs:pulsecheck"), lit("project:1")] }],
      rail: [
        { at: 0.2, active: ["builder"] },
        { at: 2.6, active: ["project"] },
      ],
      flows: [{ at: 0.3, from: CODEX, to: node("fs:pulsecheck", 0.5, 0.4), label: "file edits" }],
      card: {
        id: "files",
        kicker: "Files",
        title: "The real git diff, as blocks",
        sections: [
          harness("anvil-workers/src/ports.rs", [
            "// read real git status + diff from the repo",
            linked("async fn inspect_workspace_diff(&self, path: &str)", node("fs:pulsecheck", 0.5, 0.4), "pulsecheck's files", "above"),
            "    -> Result<WorkspaceEvidence>;",
          ]),
          picture("anvil-iso/src/scene.rs", [
            "VizEvent::WorkspaceFileEdited { project_id, paths, .. } => {",
            linked("    let proj = self.ensure_project(&project_id, tick);", node("project:1", 0.9, 0.37), "notes-cli (2nd project)", "below"),
            "    apply_fs_file_edits(proj, …);",
            "}",
          ]),
        ],
      },
    },

    {
      beat: replay,
      events: [
        [0.4, 231],
        [1.4, 364], // scrub to the end of the run
        [1.8, 364],
        [2.8, 3], // rewind
        [3.1, 3],
        [4.3, 364], // replay
      ],
      camera: { move: 1.1, target: { kind: "fit", zoomMul: 1.0 }, drift: 0.006 },
      captions: [{ at: 0.15, text: "The whole picture is redrawn from the harness's event log, so you can rewind any moment." }],
      spotlight: [{ at: 0.1, focus: [{ kind: "dom", selector: DOCK }], dim: 0.3 }],
      rail: [{ at: 0.1, active: [] }],
      pointer: [
        { t: -0.1, at: { kind: "canvas", fx: 0.6, fy: 0.8 }, opacity: 0 },
        { t: 0.1, at: { kind: "canvas", fx: 0.58, fy: 0.82 }, opacity: 1 },
        { t: 0.4, at: SLIDER, opacity: 1 },
        { t: 4.3, at: SLIDER, opacity: 1 },
        { t: 4.6, at: SLIDER, opacity: 0 },
      ],
      holds: [{ start: 0.4, end: 4.2 }],
      focusRings: [{ selector: DOCK, start: 0.2, end: 4.55 }],
      card: {
        id: "replay",
        kicker: "Event log",
        title: "Every step is an event you can replay",
        sections: [
          harness("anvil-messages/src/ingress.rs", [
            "self.events.send(IngressEvent::MessageStored {",
            "    message: stored.clone(),",
            "});",
          ]),
          picture("anvil-iso/src/macros.rs", [
            "// the picture is rebuilt by replaying events",
            "iso_emit!(engine, MessageStored { seq: 1, … });",
          ]),
        ],
      },
    },

    { beat: title, events: [[title.duration, 364]] },
  ],
  { cardLayout: { x: 22, y: 64, width: 556 } }
);

// ---------------------------------------------------------------------------------------------
// The edit
// ---------------------------------------------------------------------------------------------

const spec: MotionSpec = {
  id: "explainer",
  title: "How the harness works",
  duration: DURATION,
  captionStyle: "subtitle",
  camera: [],
  ...beats.tracks,

  spotlight: { start: history.start + UNDER_CARD, end: replay.end - 0.1, dim: 0.42, keys: beats.spotlightKeys },

  stageRail: {
    start: 0.2,
    end: title.start + 0.1,
    steps: [
      { id: "chat", label: "Chat" },
      { id: "history", label: "History stack" },
      { id: "crate", label: "Burst crate" },
      { id: "cat", label: "Categorizer" },
      { id: "lanes", label: "Lanes" },
      { id: "project", label: "Project stack" },
      { id: "builder", label: "Builder" },
      { id: "bus", label: "Outbound bus" },
    ],
    keys: beats.railKeys,
  },

  titleCard: {
    start: title.start,
    kicker: "Anvil Agents · how the harness works",
    headline: "One message, start to finish.",
    sub: "Every shape is a real part of the Rust harness, redrawn from its event log.",
    style: "flow",
    steps: PIPELINE,
    footer: "Anvil Agents · local-first agent harness in Rust",
  },
};

export const HARNESS_EXPLAINER: StudioStoryboard = {
  spec,
  recordingUrl: "/recordings/real-full-lifecycle.json",
};
