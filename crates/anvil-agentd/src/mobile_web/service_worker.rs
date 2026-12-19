//! Dedicated `/mobile/sw.js` Service Worker handler with deterministic content-hashed
//! cache versioning and `Service-Worker-Allowed: /mobile` scope header.

use std::sync::OnceLock;

use axum::http::{HeaderName, header};
use axum::response::IntoResponse;

use super::shell_version;

pub(crate) const SW_TEMPLATE_JS: &str = include_str!("assets/sw.js");

const SERVICE_WORKER_ALLOWED: HeaderName = HeaderName::from_static("service-worker-allowed");

/// Return the rendered Service Worker script with its deterministic content-hash cache version.
pub fn rendered_service_worker_js() -> &'static str {
    static RENDERED: OnceLock<String> = OnceLock::new();
    RENDERED
        .get_or_init(|| SW_TEMPLATE_JS.replace("__ANVIL_SHELL_VERSION__", shell_version()))
        .as_str()
}

pub async fn mobile_service_worker_js() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
            (SERVICE_WORKER_ALLOWED, "/mobile"),
        ],
        rendered_service_worker_js(),
    )
}
