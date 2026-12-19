//! Embedded PWA favicon and app icon assets for `/mobile`.

use axum::http::header;
use axum::response::IntoResponse;

pub(crate) const MOBILE_FAVICON_PNG: &[u8] =
    include_bytes!("../../../../apps/excalidraw-bridge/public/favicon.png");
pub(crate) const MOBILE_ICON_192_PNG: &[u8] =
    include_bytes!("../../../../apps/excalidraw-bridge/public/icon-192.png");

pub async fn mobile_favicon_png() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        MOBILE_FAVICON_PNG,
    )
}

pub async fn mobile_icon_192_png() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        MOBILE_ICON_192_PNG,
    )
}
