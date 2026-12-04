#!/usr/bin/env bash
# Render a showcase cut from a frozen production build, so edits made while it records
# (yours or another agent's) cannot hot-reload the page mid-capture.
#
#   scripts/render-frozen.sh --cut explainer
#   scripts/render-frozen.sh --cut explainer --speed 0.9 --out ../../assets/showcase/explainer-0.9x.mp4
#   scripts/render-frozen.sh --cut explainer --stills /tmp/stills --at 5,12   (stills work too)
#
# Every argument is passed to record-showcase.mjs; --url is filled in. Env: PORT (default 5187),
# DIST (default: a fresh temp dir, removed afterwards).
set -euo pipefail

cd "$(dirname "$0")/.."
PORT="${PORT:-5187}"
OWN_DIST=0
if [[ -z "${DIST:-}" ]]; then
  DIST="$(mktemp -d -t iso-showcase-dist.XXXXXX)"
  OWN_DIST=1
fi

cleanup() {
  [[ -n "${PREVIEW_PID:-}" ]] && kill "$PREVIEW_PID" 2>/dev/null || true
  [[ "$OWN_DIST" == 1 ]] && rm -rf "$DIST"
}
trap cleanup EXIT

echo "› typecheck + build → $DIST"
npx tsc --noEmit
npx vite build --outDir "$DIST" --emptyOutDir --logLevel warn

echo "› preview on 127.0.0.1:$PORT"
npx vite preview --outDir "$DIST" --host 127.0.0.1 --port "$PORT" --strictPort >/dev/null 2>&1 &
PREVIEW_PID=$!
for _ in $(seq 1 60); do
  curl -fsS -o /dev/null "http://127.0.0.1:$PORT/" 2>/dev/null && break
  sleep 0.5
done
curl -fsS -o /dev/null "http://127.0.0.1:$PORT/" || { echo "preview did not start on port $PORT" >&2; exit 1; }

echo "› record"
node scripts/record-showcase.mjs --url "http://127.0.0.1:$PORT" "$@"
