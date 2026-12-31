//! Browser-only UI and bundled scanner fallback, embedded into the binary.

use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};

const INDEX_HTML: &str = include_str!("../web/index.html");
const STYLES_CSS: &str = include_str!("../web/styles.css");
const I18N_JS: &str = include_str!("../web/i18n.js");
const BULK_JS: &str = include_str!("../web/bulk.js");
const APP_JS: &str = include_str!("../web/app.js");
const HTML5_QRCODE_JS: &str = include_str!("../web/html5-qrcode.min.js");

const NO_CACHE: &str = "no-cache";

pub async fn index() -> Response {
    asset(INDEX_HTML, "text/html; charset=utf-8", NO_CACHE)
}

pub async fn styles() -> Response {
    asset(STYLES_CSS, "text/css; charset=utf-8", NO_CACHE)
}

pub async fn i18n_js() -> Response {
    asset(I18N_JS, "application/javascript; charset=utf-8", NO_CACHE)
}

pub async fn bulk_js() -> Response {
    asset(BULK_JS, "application/javascript; charset=utf-8", NO_CACHE)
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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use regex::Regex;

    use super::*;

    #[test]
    fn every_ui_text_is_translated_into_both_languages() {
        let definition = Regex::new(r#"(?m)^\s+"([\w.]+)":"#).unwrap();
        let mut defined: HashMap<&str, usize> = HashMap::new();
        for found in definition.captures_iter(I18N_JS) {
            *defined.entry(found.get(1).unwrap().as_str()).or_default() += 1;
        }
        for (key, count) in &defined {
            // Slovak has a plural form for 2-4 that English lacks.
            let expected = if key.ends_with(".few") { 1 } else { 2 };
            assert_eq!(*count, expected, "translations of {key}");
        }

        let in_html = Regex::new(r#"data-i18n[\w-]*="([\w.]+)""#).unwrap();
        let in_js = Regex::new(r#"\bt\(\s*"([\w.]+)""#).unwrap();
        let plural_in_js = Regex::new(r#"\btn\(\s*"([\w.]+)""#).unwrap();
        let scripts = [APP_JS, BULK_JS];
        let html = in_html.captures_iter(INDEX_HTML);
        for found in html.chain(scripts.iter().flat_map(|js| in_js.captures_iter(js))) {
            assert!(defined.contains_key(&found[1]), "missing {}", &found[1]);
        }
        for found in scripts.iter().flat_map(|js| plural_in_js.captures_iter(js)) {
            for form in ["one", "few", "other"] {
                let key = format!("{}.{form}", &found[1]);
                assert!(defined.contains_key(key.as_str()), "missing {key}");
            }
        }
    }
}
