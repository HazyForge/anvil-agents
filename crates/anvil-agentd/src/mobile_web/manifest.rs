//! PWA Web App Manifest served at `/mobile/manifest.json`.

use axum::http::header;
use axum::response::IntoResponse;

pub(crate) const MOBILE_MANIFEST_JSON: &str = r##"{
  "id": "/mobile",
  "name": "Anvil Agents",
  "short_name": "Anvil",
  "description": "Local-first multi-node AI agent harness, Inbox Reels, Chat & Guidelines Viewer",
  "start_url": "/mobile",
  "scope": "/mobile",
  "display": "standalone",
  "orientation": "portrait-primary",
  "background_color": "#0b0e14",
  "theme_color": "#0b0e14",
  "icons": [
    { "src": "/mobile/icon-192.png", "sizes": "192x192", "type": "image/png", "purpose": "any" },
    { "src": "/mobile/favicon.png", "sizes": "64x64", "type": "image/png", "purpose": "any" }
  ]
}"##;

pub async fn mobile_manifest_json() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "application/manifest+json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        MOBILE_MANIFEST_JSON,
    )
}
