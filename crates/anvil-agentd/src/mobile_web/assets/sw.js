/* Anvil Agents Mobile PWA Service Worker
 *
 * Caches ONLY the public static `/mobile` application shell under a deterministic
 * content-hashed cache version so stale shells are evicted automatically on deploy.
 *
 * SECURITY INVARIANT:
 * `/v1/*` (including `/v1/rpc`, `/v1/ws`, `/v1/health`, `/v1/pair/*`, `/v1/chat/*`),
 * all non-GET requests, and any request carrying an `Authorization` header are
 * strictly network-only and are NEVER cached.
 */

const CACHE_PREFIX = "anvil-mobile-shell-";
const SHELL_VERSION = "__ANVIL_SHELL_VERSION__";
const CACHE_NAME = CACHE_PREFIX + SHELL_VERSION;

const PRECACHE_URLS = [
  "/mobile",
  "/mobile/",
  "/mobile/manifest.json",
  "/mobile/favicon.png",
  "/mobile/icon-192.png",
  `/mobile/styles.css?v=${SHELL_VERSION}`,
  `/mobile/guidelines.css?v=${SHELL_VERSION}`,
  `/mobile/app.js?v=${SHELL_VERSION}`,
  `/mobile/inbox.js?v=${SHELL_VERSION}`,
  `/mobile/guidelines.js?v=${SHELL_VERSION}`,
];

const STATIC_SHELL_PATHS = new Set([
  "/mobile",
  "/mobile/",
  "/mobile/manifest.json",
  "/mobile/favicon.png",
  "/mobile/icon-192.png",
  "/favicon.png",
  "/mobile/styles.css",
  "/mobile/guidelines.css",
  "/mobile/app.js",
  "/mobile/inbox.js",
  "/mobile/guidelines.js",
]);

const OFFLINE_FALLBACK_HTML = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
  <meta name="theme-color" content="#0b0e14" />
  <title>Anvil Agents — Offline</title>
  <style>
    body {
      margin: 0; min-height: 100dvh; display: flex; align-items: center; justify-content: center;
      background: #0b0e14; color: #eef2f8;
      font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "Segoe UI", sans-serif;
      padding: 20px; box-sizing: border-box;
    }
    .box {
      max-width: 360px; width: 100%; background: #131823;
      border: 1px solid rgba(255,255,255,0.1); border-radius: 18px;
      padding: 22px; text-align: center;
    }
    h1 { margin: 0 0 8px; font-size: 19px; }
    p { margin: 0 0 16px; color: #8f9bb3; font-size: 14px; line-height: 1.45; }
    button {
      background: #ff7a2f; color: #111; border: none; border-radius: 12px;
      padding: 11px 18px; font-size: 15px; font-weight: 700; cursor: pointer;
    }
  </style>
</head>
<body>
  <div class="box">
    <h1>Anvil Daemon Unreachable</h1>
    <p>You appear to be offline or the daemon is restarting. Authenticated RPC and live chat require a live connection.</p>
    <button type="button" onclick="location.reload()">Retry Connection</button>
  </div>
</body>
</html>`;

function isNetworkOnlyRequest(request, url) {
  if (request.method !== "GET") return true;
  if (url.origin !== self.location.origin) return true;
  if (request.headers && request.headers.has("authorization")) return true;
  if (url.pathname === "/v1" || url.pathname.startsWith("/v1/")) return true;
  if (url.pathname === "/mobile/sw.js") return true;
  return false;
}

self.addEventListener("install", (event) => {
  event.waitUntil(
    caches
      .open(CACHE_NAME)
      .then((cache) => cache.addAll(PRECACHE_URLS))
      .catch(() => {})
      .then(() => self.skipWaiting()),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys
            .filter((k) => k.startsWith(CACHE_PREFIX) && k !== CACHE_NAME)
            .map((k) => caches.delete(k)),
        ),
      )
      .then(() => self.clients.claim()),
  );
});

self.addEventListener("message", (event) => {
  if (event.data && event.data.type === "SKIP_WAITING") {
    self.skipWaiting();
  }
});

self.addEventListener("fetch", (event) => {
  const req = event.request;
  let url;
  try {
    url = new URL(req.url);
  } catch {
    return;
  }

  // Strictly network-only for /v1/* RPC/WS/API endpoints, authenticated requests, and non-GETs.
  if (isNetworkOnlyRequest(req, url)) {
    return;
  }

  // Only handle static /mobile shell navigations and allowlisted shell assets.
  if (!STATIC_SHELL_PATHS.has(url.pathname)) {
    return;
  }

  if (req.mode === "navigate" || url.pathname === "/mobile" || url.pathname === "/mobile/") {
    event.respondWith(
      fetch(req)
        .then((resp) => {
          if (resp && resp.ok && resp.type === "basic") {
            const copy = resp.clone();
            caches.open(CACHE_NAME).then((cache) => cache.put("/mobile", copy)).catch(() => {});
          }
          return resp;
        })
        .catch(() =>
          caches.open(CACHE_NAME).then((cache) =>
            cache.match("/mobile").then((cached) =>
              cached ||
              new Response(OFFLINE_FALLBACK_HTML, {
                status: 503,
                headers: { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" },
              }),
            ),
          ),
        ),
    );
    return;
  }

  // Cache-first for immutable versioned /mobile static shell assets.
  event.respondWith(
    caches.open(CACHE_NAME).then((cache) =>
      cache.match(req).then((cached) => {
        if (cached) return cached;
        return fetch(req)
          .then((resp) => {
            if (resp && resp.ok && resp.type === "basic") {
              cache.put(req, resp.clone()).catch(() => {});
            }
            return resp;
          })
          .catch(() => new Response("Offline", { status: 503, headers: { "Content-Type": "text/plain; charset=utf-8" } }));
      }),
    ),
  );
});
