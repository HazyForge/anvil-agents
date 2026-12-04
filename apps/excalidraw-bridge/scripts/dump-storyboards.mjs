#!/usr/bin/env node
// Print every storyboard's MotionSpec as JSON (or one cut with --cut <name>).
// Loads the TypeScript sources through Vite, so it always matches what the app plays.
// Handy for diffing an edit:  node scripts/dump-storyboards.mjs --cut explainer > before.json
import { createServer } from "vite";

const i = process.argv.indexOf("--cut");
const cut = i > 0 ? process.argv[i + 1] : null;

const server = await createServer({ server: { middlewareMode: true }, appType: "custom", logLevel: "error" });
try {
  const { STORYBOARDS } = await server.ssrLoadModule("/src/showcase/storyboards/index.ts");
  const out = cut ? STORYBOARDS[cut] : STORYBOARDS;
  if (!out) throw new Error(`unknown cut "${cut}" (have: ${Object.keys(STORYBOARDS).join(", ")})`);
  process.stdout.write(JSON.stringify(out, null, 1) + "\n");
} finally {
  await server.close();
}
