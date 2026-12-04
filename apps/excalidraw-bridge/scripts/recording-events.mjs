#!/usr/bin/env node
// List a recorded event stream so a storyboard can key `events`, typing cues and chat targets to it.
//
//   node scripts/recording-events.mjs public/recordings/real-full-lifecycle.json
//   node scripts/recording-events.mjs <recording> --chat               (chat bubble ids → event index)
//   node scripts/recording-events.mjs <recording> --type project_upserted,work_queued
//   node scripts/recording-events.mjs <recording> --grep pulsecheck --from 30 --to 120
//   node scripts/recording-events.mjs <recording> --types              (event types with counts)
//
// Columns: event index, the recorded time in seconds, the type, then a one-line summary of the
// most telling fields. Seeking applies events[0..cursor), so to show event #i key the cursor to i + 1.
// Chat ids match the studio's `data-chat` attribute: m<seq> for user messages, a<seq> for replies.

import { readFileSync } from "node:fs";

const argv = process.argv.slice(2);
const file = argv.find((a) => !a.startsWith("--") && !isValueOf(a));
if (!file) {
  console.error("usage: recording-events.mjs <recording.json> [--chat] [--types] [--type a,b] [--grep text] [--from i] [--to i] [--width n]");
  process.exit(1);
}

function isValueOf(a) {
  const i = argv.indexOf(a);
  return i > 0 && ["--type", "--grep", "--from", "--to", "--width"].includes(argv[i - 1]);
}
function opt(name) {
  const i = argv.indexOf(`--${name}`);
  return i >= 0 ? argv[i + 1] : undefined;
}
const flag = (name) => argv.includes(`--${name}`);

const rec = JSON.parse(readFileSync(file, "utf8"));
const events = Array.isArray(rec) ? rec : rec.events;
const offsets = Array.isArray(rec.event_offsets_ms) ? rec.event_offsets_ms : null;
const width = Number(opt("width") ?? 150);

if (flag("types")) {
  const counts = new Map();
  events.forEach((e, i) => {
    const c = counts.get(e.type) ?? { n: 0, first: i };
    c.n++;
    counts.set(e.type, c);
  });
  for (const [type, c] of counts) console.log(`${String(c.n).padStart(4)}  ${type.padEnd(30)} first at #${c.first}`);
  process.exit(0);
}

if (flag("chat")) {
  events.forEach((e, i) => {
    if (e.type === "message_stored" && e.sender !== "assistant") {
      console.log(`m${e.seq}`.padEnd(5), `#${i}`.padStart(5), " user     ", clip(e.content, width - 24));
    } else if (e.type === "outbound_delivered") {
      const mode = e.mode ?? (e.composed ? "composed" : "");
      console.log(`a${e.seq}`.padEnd(5), `#${i}`.padStart(5), ` ${mode.padEnd(9)}`, clip(e.content, width - 24));
    }
  });
  process.exit(0);
}

const types = opt("type")?.split(",").map((s) => s.trim());
const grep = opt("grep")?.toLowerCase();
const from = Number(opt("from") ?? 0);
const to = Number(opt("to") ?? events.length - 1);

// Fields that usually say the most, in order; everything else short and scalar follows.
const PRIORITY = [
  "seq", "burst_seq", "clause_index", "project_id", "work_id", "lane", "intent", "mode", "name", "title",
  "tool_name", "capability_name", "harness", "model", "flush_reason", "clause_count", "pending_count",
  "item_count", "paths", "message_seqs", "success", "content", "summary", "result_summary", "preview",
];
const SKIP = new Set(["type", "id", "burst_id", "call_id", "batch_id", "invocation_id", "tool_call_id", "thread_id", "message_id"]);

for (let i = from; i <= to && i < events.length; i++) {
  const e = events[i];
  if (types && !types.includes(e.type)) continue;
  if (grep && !JSON.stringify(e).toLowerCase().includes(grep)) continue;
  const t = offsets ? (offsets[i] / 1000).toFixed(1).padStart(6) + "s" : "";
  console.log(`#${String(i).padStart(4)} ${t}  ${e.type.padEnd(28)} ${clip(summary(e), width - 46)}`);
}

function summary(e) {
  const keys = [...PRIORITY.filter((k) => k in e), ...Object.keys(e).filter((k) => !PRIORITY.includes(k))];
  const parts = [];
  for (const k of keys) {
    if (SKIP.has(k)) continue;
    const v = e[k];
    if (v === null || v === undefined || v === "") continue;
    if (Array.isArray(v)) {
      if (v.length && v.every((x) => typeof x !== "object")) parts.push(`${k}=[${v.join(",")}]`);
      continue;
    }
    if (typeof v === "object") continue;
    parts.push(`${k}=${typeof v === "string" ? JSON.stringify(v) : v}`);
  }
  return parts.join(" ");
}

function clip(s, n) {
  const one = String(s ?? "").replace(/\s+/g, " ");
  return one.length > n ? one.slice(0, Math.max(0, n - 1)) + "…" : one;
}
