//! Browser-only UI and bundled scanner fallback, embedded into the binary.

use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};

const INDEX_HTML: &str = include_str!("../web/index.html");
const STYLES_CSS: &str = include_str!("../web/styles.css");
const APP_JS: &str = include_str!("../web/app.js");
const HTML5_QRCODE_JS: &str = include_str!("../web/html5-qrcode.min.js");

const NO_CACHE: &str = "no-cache";

pub async fn index() -> Response {
    asset(INDEX_HTML, "text/html; charset=utf-8", NO_CACHE)
}

pub async fn styles() -> Response {
    asset(STYLES_CSS, "text/css; charset=utf-8", NO_CACHE)
}

pub async fn app_js() -> Response {
    asset(APP_JS, "application/javascript; charset=utf-8", NO_CACHE)
}

pub async fn html5_qrcode() -> Response {
    // Pinned library version (2.3.8); safe to cache for longer than the app's own assets.
    asset(
        HTML5_QRCODE_JS,
        "application/javascript; charset=utf-8",
        "public, max-age=604800",
    )
}

fn asset(body: &'static str, content_type: &'static str, cache_control: &'static str) -> Response {
    let mut response = body.into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    response
}
