//! Modular embedded mobile-first PWA interface served directly by `anvil-agentd` at `/mobile`.
//!
//! Speaks the canonical `/v1/*` mobile slice (`/v1/pair/claim`, `/v1/health`, `/v1/cluster`,
//! `/v1/chat/timeline`, `/v1/chat/pending`, `/v1/rpc`, `/v1/ws`) with zero frontend build steps so
//! an iPhone or Android browser can connect immediately to any peer daemon (Leader or Follower)
//! for Inbox Reels, Chat, Aside Advisor, and Guidelines viewing (Contexts, System Prompts,
//! Context Composition, Skills + `SKILL.md` viewer, and Policies).

pub mod icons;
pub mod manifest;
pub mod service_worker;

use std::sync::OnceLock;

use axum::Router;
use axum::http::{HeaderName, HeaderValue, header};
use axum::middleware::{self, Next};
use axum::response::IntoResponse;
use axum::routing::get;
use sha2::{Digest, Sha256};

const HEADER_CSP: HeaderName = HeaderName::from_static("content-security-policy");
const HEADER_X_FRAME_OPTIONS: HeaderName = HeaderName::from_static("x-frame-options");
const HEADER_X_CONTENT_TYPE_OPTIONS: HeaderName = HeaderName::from_static("x-content-type-options");
const HEADER_REFERRER_POLICY: HeaderName = HeaderName::from_static("referrer-policy");

const MOBILE_WEB_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self' http: https: ws: wss:; object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'";

async fn mobile_security_headers(
    req: axum::extract::Request,
    next: Next,
) -> axum::response::Response {
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(HEADER_CSP, HeaderValue::from_static(MOBILE_WEB_CSP));
    headers.insert(HEADER_X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        HEADER_X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HEADER_REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}

pub use icons::{mobile_favicon_png, mobile_icon_192_png};
pub use manifest::mobile_manifest_json;
pub use service_worker::{mobile_service_worker_js, rendered_service_worker_js};

const INDEX_HTML_TEMPLATE: &str = include_str!("assets/index.html");
const STYLES_CSS: &str = include_str!("assets/styles.css");
const GUIDELINES_CSS: &str = include_str!("assets/guidelines.css");
const APP_JS: &str = include_str!("assets/app.js");
const INBOX_JS: &str = include_str!("assets/inbox.js");
const GUIDELINES_JS: &str = include_str!("assets/guidelines.js");

/// Deterministic 16-hex-character SHA-256 content hash over every embedded `/mobile` shell asset.
///
/// Any edit to HTML, CSS, JS, manifest, or Service Worker automatically advances this hash so the
/// Service Worker invalidates stale shell caches and clients load fresh assets.
pub fn shell_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION
        .get_or_init(|| {
            let mut hasher = Sha256::new();
            for chunk in [
                INDEX_HTML_TEMPLATE.as_bytes(),
                STYLES_CSS.as_bytes(),
                GUIDELINES_CSS.as_bytes(),
                APP_JS.as_bytes(),
                INBOX_JS.as_bytes(),
                GUIDELINES_JS.as_bytes(),
                manifest::MOBILE_MANIFEST_JSON.as_bytes(),
                service_worker::SW_TEMPLATE_JS.as_bytes(),
            ] {
                hasher.update(chunk);
                hasher.update(b"\0");
            }
            let digest = hasher.finalize();
            let mut hex = String::with_capacity(16);
            for byte in &digest[..8] {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{byte:02x}");
            }
            hex
        })
        .as_str()
}

/// Rendered `/mobile` HTML shell with deterministic `?v=<hash>` query strings on static assets.
pub fn rendered_mobile_chat_html() -> &'static str {
    static RENDERED: OnceLock<String> = OnceLock::new();
    RENDERED
        .get_or_init(|| INDEX_HTML_TEMPLATE.replace("__ANVIL_SHELL_VERSION__", shell_version()))
        .as_str()
}

pub async fn mobile_chat_html() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        rendered_mobile_chat_html(),
    )
}

pub async fn mobile_styles_css() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        STYLES_CSS,
    )
}

pub async fn mobile_guidelines_css() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        GUIDELINES_CSS,
    )
}

pub async fn mobile_app_js() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        APP_JS,
    )
}

pub async fn mobile_inbox_js() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        INBOX_JS,
    )
}

pub async fn mobile_guidelines_js() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        GUIDELINES_JS,
    )
}

/// Mount all public `/mobile` PWA shell, static asset, manifest, icon, and Service Worker routes.
pub fn mobile_web_routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route("/mobile", get(mobile_chat_html))
        .route("/mobile/", get(mobile_chat_html))
        .route("/mobile/manifest.json", get(mobile_manifest_json))
        .route("/mobile/sw.js", get(mobile_service_worker_js))
        .route("/mobile/styles.css", get(mobile_styles_css))
        .route("/mobile/guidelines.css", get(mobile_guidelines_css))
        .route("/mobile/app.js", get(mobile_app_js))
        .route("/mobile/inbox.js", get(mobile_inbox_js))
        .route("/mobile/guidelines.js", get(mobile_guidelines_js))
        .route("/mobile/favicon.png", get(mobile_favicon_png))
        .route("/mobile/icon-192.png", get(mobile_icon_192_png))
        .route("/favicon.png", get(mobile_favicon_png))
        .layer(middleware::from_fn(mobile_security_headers))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_version_is_deterministic_16_hex_chars_and_interpolated() {
        let v1 = shell_version();
        let v2 = shell_version();
        assert_eq!(v1, v2);
        assert_eq!(v1.len(), 16);
        assert!(v1.bytes().all(|b| b.is_ascii_hexdigit()));

        let html = rendered_mobile_chat_html();
        assert!(!html.contains("__ANVIL_SHELL_VERSION__"));
        assert!(html.contains(&format!("/mobile/styles.css?v={v1}")));
        assert!(html.contains(&format!("/mobile/guidelines.css?v={v1}")));
        assert!(html.contains(&format!("/mobile/app.js?v={v1}")));
        assert!(html.contains(&format!("/mobile/inbox.js?v={v1}")));
        assert!(html.contains(&format!("/mobile/guidelines.js?v={v1}")));

        let sw = rendered_service_worker_js();
        assert!(!sw.contains("__ANVIL_SHELL_VERSION__"));
        assert!(sw.contains(&format!("const SHELL_VERSION = \"{v1}\";")));
        assert!(sw.contains("anvil-mobile-shell-"));
    }

    #[test]
    fn manifest_is_valid_installable_pwa_json() {
        let parsed: serde_json::Value =
            serde_json::from_str(manifest::MOBILE_MANIFEST_JSON).expect("valid manifest JSON");
        assert_eq!(parsed["start_url"], "/mobile");
        assert_eq!(parsed["scope"], "/mobile");
        assert_eq!(parsed["display"], "standalone");
        let icons = parsed["icons"].as_array().expect("icons array");
        assert!(icons.iter().any(|i| i["src"] == "/mobile/icon-192.png"));
    }

    #[test]
    fn service_worker_strictly_bypasses_v1_rpc_and_auth_headers() {
        let sw = rendered_service_worker_js();
        assert!(sw.contains("url.pathname.startsWith(\"/v1/\")"));
        assert!(sw.contains("request.headers.has(\"authorization\")"));
        assert!(sw.contains("request.method !== \"GET\""));
        assert!(sw.contains("OFFLINE_FALLBACK_HTML"));
        assert!(sw.contains("caches.delete"));
    }

    #[test]
    fn guidelines_js_wires_all_phase1_rpcs_and_admin_gating() {
        for op in [
            "list_composable_contexts",
            "list_system_prompts",
            "preview_composed_contexts",
            "inspect_context_composition",
            "inspect_building_execution",
            "list_available_skills",
            "get_skill_content",
            "get_runtime_policies",
        ] {
            assert!(
                GUIDELINES_JS.contains(op),
                "guidelines.js must call /v1/rpc op `{op}`"
            );
        }
        assert!(GUIDELINES_JS.contains("isAdmin()"));
        assert!(GUIDELINES_JS.contains("Read-Only"));
        assert!(APP_JS.contains("navigator.serviceWorker"));
        assert!(APP_JS.contains("/mobile/sw.js"));
    }

    #[test]
    fn served_javascript_assets_pass_node_syntax_check_if_available() {
        let Ok(status) = std::process::Command::new("node").arg("--version").status() else {
            return;
        };
        if !status.success() {
            return;
        }
        let tmp = std::env::temp_dir().join(format!(
            "anvil-mobile-js-check-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        for (name, content) in [
            ("app.js", APP_JS),
            ("inbox.js", INBOX_JS),
            ("guidelines.js", GUIDELINES_JS),
            ("sw.js", rendered_service_worker_js()),
        ] {
            let p = tmp.join(name);
            std::fs::write(&p, content).expect("write js");
            let out = std::process::Command::new("node")
                .arg("--check")
                .arg(&p)
                .output()
                .expect("run node --check");
            assert!(
                out.status.success(),
                "node --check failed for {name}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
