#!/usr/bin/env node
// Frame-accurate recorder for Iso Studio showcase edits (`?showcase`, played by src/iso-motion).
//
// Drives the real app under Playwright's virtual clock — every requestAnimationFrame,
// performance.now() and timer advances exactly one video frame at a time — then pipes
// screenshots into ffmpeg. Slow machines produce the same smooth 1080p result, just slower.
//
// Requirements: a running studio (`pnpm dev`), `playwright` resolvable from this folder
// (or any parent node_modules), a Chromium build, and `ffmpeg` on PATH.
//
//   node scripts/record-showcase.mjs --url http://127.0.0.1:5177 --cut explainer
//
// Options: --cut explainer|promo (storyboards in src/showcase/storyboards)
//          --out <mp4 path> (default ../../assets/showcase/<cut name>.mp4)
//          --speed 1 (0.85 = 15% slower, longer video)  --fps 30
//          --width 1536 --height 864 --scale 1.25 (→ 1920×1080)
//          --from 0 --to <end>  (script seconds, i.e. the times in the storyboard)
//          --poster <png path, captured at --poster-at script seconds>  --chrome <path>  (or CHROME_PATH)
//          --stills <dir> --at 4.5,9,13.2  (PNG stills at those script seconds instead of a video)
//          --probe project:0,belt  (with --stills: print those nodes' screen rects at each time)
//          --nodes  (with --stills: list every scene node id and rect at each time; * = on screen)

import { spawn } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";

import { chromium } from "playwright";

function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (!a.startsWith("--")) continue;
    const key = a.slice(2);
    const next = argv[i + 1];
    if (next === undefined || next.startsWith("--")) out[key] = true;
    else {
      out[key] = next;
      i++;
    }
  }
  return out;
}

function findChromium() {
  if (process.env.CHROME_PATH) return process.env.CHROME_PATH;
  const cache = join(homedir(), ".cache", "ms-playwright");
  if (!existsSync(cache)) return undefined;
  const builds = readdirSync(cache)
    .filter((d) => /^chromium-\d+$/.test(d))
    .sort((a, b) => Number(b.split("-")[1]) - Number(a.split("-")[1]));
  for (const b of builds) {
    for (const rel of ["chrome-linux64/chrome", "chrome-linux/chrome"]) {
      const p = join(cache, b, rel);
      if (existsSync(p)) return p;
    }
  }
  return undefined;
}

const args = parseArgs(process.argv.slice(2));

// Without --stills this script renders (and overwrites) a video, so refuse anything it doesn't know
// rather than rendering with defaults.
const KNOWN_FLAGS = new Set([
  "url", "cut", "out", "speed", "fps", "width", "height", "scale", "from", "to",
  "poster", "poster-at", "chrome", "stills", "at", "probe", "nodes", "help",
]);
const unknown = Object.keys(args).filter((k) => !KNOWN_FLAGS.has(k));
if (args.help || unknown.length) {
  if (unknown.length) console.error(`unknown option(s): ${unknown.map((k) => `--${k}`).join(", ")}\n`);
  const { readFileSync } = await import("node:fs");
  const { fileURLToPath } = await import("node:url");
  const lines = readFileSync(fileURLToPath(import.meta.url), "utf8").split("\n").slice(1);
  const end = lines.findIndex((line) => !line.startsWith("//"));
  const header = lines.slice(0, end < 0 ? lines.length : end).map((line) => line.replace(/^\/\/ ?/, ""));
  console.error(header.join("\n"));
  process.exit(unknown.length ? 2 : 0);
}

const baseUrl = String(args.url ?? "http://127.0.0.1:5177").replace(/\/$/, "");
const cut = String(args.cut ?? "explainer");
const DEFAULT_OUT = {
  explainer: "anvil-harness-explainer.mp4",
  promo: "anvil-visual-factory.mp4",
  conveyor: "anvil-categorizer-conveyor.mp4",
};
const outPath = resolve(String(args.out ?? `../../assets/showcase/${DEFAULT_OUT[cut] ?? `${cut}.mp4`}`));
const stillsDir = args.stills ? resolve(String(args.stills)) : null;
const stillTimes = String(args.at ?? "")
  .split(",")
  .map((v) => Number(v.trim()))
  .filter((v) => Number.isFinite(v));
const probeNodes = args.probe ? String(args.probe).split(",").map((v) => v.trim()).filter(Boolean) : [];
const fps = Number(args.fps ?? 30);
const speed = Number(args.speed ?? 1);
const width = Number(args.width ?? 1536);
const height = Number(args.height ?? 864);
const scale = Number(args.scale ?? 1.25);
const from = Number(args.from ?? 0);
const posterPath = args.poster ? resolve(String(args.poster)) : null;
const posterAt = Number(args["poster-at"] ?? 4.8);
const executablePath = args.chrome ? String(args.chrome) : findChromium();

mkdirSync(stillsDir ?? dirname(outPath), { recursive: true });

const browser = await chromium.launch({ executablePath });
const page = await browser.newPage({
  viewport: { width, height },
  deviceScaleFactor: scale,
});
page.on("pageerror", (err) => console.error("[page error]", err.message));

// install() alone keeps time flowing in real time; pause it so only runFor() advances the page.
const clockStart = Date.parse("2026-12-04T10:00:00Z");
await page.clock.install({ time: clockStart });
await page.clock.pauseAt(clockStart + 5_000);
await page.goto(`${baseUrl}/?showcase=hold&cut=${encodeURIComponent(cut)}&speed=${speed}`, {
  waitUntil: "domcontentloaded",
});

// Let WASM init + recording load progress under the frozen clock.
const readyDeadline = Date.now() + 60_000;
for (;;) {
  const status = await page.evaluate(() => window.__isoMotion?.status ?? "missing");
  if (status === "ready") break;
  if (Date.now() > readyDeadline) throw new Error(`showcase never became ready (status=${status})`);
  await page.clock.runFor(50);
  await page.waitForTimeout(30);
}

const { id: pageCut, scriptDuration, speed: pageSpeed } = await page.evaluate(() => ({
  id: window.__isoMotion.id,
  scriptDuration: window.__isoMotion.scriptDuration,
  speed: window.__isoMotion.speed,
}));
if (Math.abs(pageSpeed - speed) > 1e-6) {
  throw new Error(`page clamped speed to ${pageSpeed} (requested ${speed}); use 0.25–2`);
}
if (pageCut !== cut) throw new Error(`page is playing cut "${pageCut}", not "${cut}"`);

// Stills mode: seek to each time, let React + layout settle, and save a PNG per time.
if (stillsDir) {
  if (stillTimes.length === 0) throw new Error("--stills needs --at <t1,t2,...>");
  await page.evaluate(() => document.fonts.ready);
  for (const t of stillTimes) {
    // Seek twice so leaders measure the callout lines rendered by the first pass.
    for (let pass = 0; pass < 2; pass++) {
      await page.evaluate((tt) => window.__isoMotion.seek(tt), t);
      for (let i = 0; i < 6; i++) {
        await page.clock.runFor(16);
        await page.waitForTimeout(10);
      }
    }
    const file = join(stillsDir, `${cut}-${t.toFixed(2)}.png`);
    await page.screenshot({ path: file });
    process.stdout.write(`  ${file}\n`);
    for (const nodeId of probeNodes) {
      const r = await page.evaluate((id) => window.__isoMotion.nodeRect(id), nodeId);
      const fmt = r ? `x=${r.x.toFixed(0)} y=${r.y.toFixed(0)} w=${r.width.toFixed(0)} h=${r.height.toFixed(0)}` : "not found";
      process.stdout.write(`    ${nodeId}: ${fmt}\n`);
    }
    if (args.nodes) {
      const vw = width;
      const vh = height;
      const nodes = await page.evaluate(() => window.__isoMotion.nodes());
      for (const { id, rect: r } of nodes) {
        const on = r && r.x + r.width > 0 && r.y + r.height > 0 && r.x < vw && r.y < vh;
        const fmt = r ? `x=${r.x.toFixed(0)} y=${r.y.toFixed(0)} w=${r.width.toFixed(0)} h=${r.height.toFixed(0)}` : "-";
        process.stdout.write(`    ${on ? "*" : " "} ${id.padEnd(28)} ${fmt}\n`);
      }
    }
  }
  await browser.close();
  process.exit(0);
}
const to = Math.min(scriptDuration, Number(args.to ?? scriptDuration));

// Settle layout, fonts and the first camera frame before rolling.
await page.evaluate((t) => window.__isoMotion.seek(t), from);
for (let i = 0; i < 20; i++) {
  await page.clock.runFor(16);
  await page.waitForTimeout(10);
}
await page.evaluate(() => document.fonts.ready);
await page.evaluate(() => window.__isoMotion.play());

const flushReact = () =>
  page.evaluate(
    () =>
      new Promise((resolveFlush) => {
        const ch = new MessageChannel();
        ch.port1.onmessage = () => {
          const ch2 = new MessageChannel();
          ch2.port1.onmessage = () => resolveFlush();
          ch2.port2.postMessage(0);
        };
        ch.port2.postMessage(0);
      })
  );

const ffmpeg = spawn(
  "ffmpeg",
  [
    "-y",
    "-loglevel", "error",
    "-f", "image2pipe",
    "-framerate", String(fps),
    "-i", "-",
    "-c:v", "libx264",
    "-preset", "slow",
    "-crf", "16",
    "-pix_fmt", "yuv420p",
    "-movflags", "+faststart",
    outPath,
  ],
  { stdio: ["pipe", "inherit", "inherit"] }
);
const ffmpegDone = new Promise((res, rej) => {
  ffmpeg.on("close", (code) => (code === 0 ? res() : rej(new Error(`ffmpeg exited ${code}`))));
});

// Video length stretches by 1/speed; the page converts wall time back to script time.
const totalFrames = Math.round(((to - from) / speed) * fps);
let virtualMs = 0;
const started = Date.now();
let posterWritten = false;

for (let frame = 0; frame <= totalFrames; frame++) {
  const targetMs = Math.round((frame * 1000) / fps);
  if (targetMs > virtualMs) {
    await page.clock.runFor(targetMs - virtualMs);
    virtualMs = targetMs;
  }
  await flushReact();
  const png = await page.screenshot({ type: "png" });
  if (!ffmpeg.stdin.write(png)) {
    await new Promise((r) => ffmpeg.stdin.once("drain", r));
  }
  const t = from + (frame / fps) * speed;
  if (posterPath && !posterWritten && t >= posterAt) {
    writeFileSync(posterPath, png);
    posterWritten = true;
  }
  if (frame % fps === 0) {
    const elapsed = ((Date.now() - started) / 1000).toFixed(0);
    process.stdout.write(`\r  t=${t.toFixed(1)}s / ${to}s  (frame ${frame}/${totalFrames}, ${elapsed}s wall)`);
  }
}

ffmpeg.stdin.end();
await ffmpegDone;
await browser.close();
process.stdout.write(`\nWrote ${outPath}\n`);
