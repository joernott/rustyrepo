//! The OpenAPI listener's own files: Swagger UI (vendored, see
//! `apidocs/update.sh`) and the OpenAPI document with this listener as its
//! server. The API itself is the same router as on the admin listener, with
//! the same authentication.

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::AppState;

const INDEX: &str = include_str!("../apidocs/index.html");
const INIT_JS: &str = include_str!("../apidocs/init.js");
const LOGO: &str = include_str!("../ui/logo.svg");
// Swagger UI, Apache-2.0 (vendor/LICENSE, vendor/NOTICE; bundled libraries
// in vendor/swagger-ui-bundle.js.LICENSE.txt).
const VENDOR: &[(&str, &str, &str)] = &[
    ("swagger-ui-bundle.js", "text/javascript; charset=utf-8", include_str!("../apidocs/vendor/swagger-ui-bundle.js")),
    ("swagger-ui.css", "text/css; charset=utf-8", include_str!("../apidocs/vendor/swagger-ui.css")),
    ("LICENSE", "text/plain; charset=utf-8", include_str!("../apidocs/vendor/LICENSE")),
    ("NOTICE", "text/plain; charset=utf-8", include_str!("../apidocs/vendor/NOTICE")),
    (
        "swagger-ui-bundle.js.LICENSE.txt",
        "text/plain; charset=utf-8",
        include_str!("../apidocs/vendor/swagger-ui-bundle.js.LICENSE.txt"),
    ),
    ("VERSION", "text/plain; charset=utf-8", include_str!("../apidocs/vendor/VERSION")),
];

/// Swagger UI sets styles in `style` attributes, hence `'unsafe-inline'` for
/// styles (on this listener only). Scripts only from this listener, no other
/// origins: nothing is loaded from the internet.
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; \
                   font-src 'self' data:; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; \
                   base-uri 'none'";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(|| async { text("text/html; charset=utf-8", INDEX) }))
        .route("/init.js", get(|| async { text("text/javascript; charset=utf-8", INIT_JS) }))
        .route("/logo.svg", get(|| async { text("image/svg+xml", LOGO) }))
        .route("/openapi.json", get(|| async { text("application/json", document()) }))
        .route("/vendor/{name}", get(vendor))
}

/// The OpenAPI document with a relative server: "Try it out" sends its
/// requests to this listener, whatever name or port it is reached by.
fn document() -> &'static str {
    static DOC: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DOC.get_or_init(|| {
        let mut doc: serde_json::Value = serde_json::from_str(crate::api::OPENAPI).expect("openapi.json is valid JSON");
        doc["servers"] = serde_json::json!([{ "url": "/", "description": "this listener" }]);
        doc.to_string()
    })
}

async fn vendor(axum::extract::Path(name): axum::extract::Path<String>) -> Response {
    match VENDOR.iter().find(|(n, _, _)| *n == name) {
        Some((_, ty, body)) => {
            let mut r = text(ty, body);
            r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("max-age=86400"));
            r
        }
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

fn text(content_type: &'static str, body: &'static str) -> Response {
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

/// Added to every response of the OpenAPI listener.
pub async fn security_headers(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_points_at_this_listener() {
        let doc: serde_json::Value = serde_json::from_str(document()).unwrap();
        assert_eq!(doc["servers"][0]["url"], "/");
        assert!(doc["paths"].as_object().unwrap().len() > 40);
    }

    /// The OpenAPI document carries the version of the program.
    #[test]
    fn document_version_is_the_program_version() {
        let doc: serde_json::Value = serde_json::from_str(crate::api::OPENAPI).unwrap();
        assert_eq!(doc["info"]["version"], env!("CARGO_PKG_VERSION"));
    }

    /// The page loads nothing from other sites and switches off the validator.
    #[test]
    fn no_third_party_requests() {
        for (name, page) in [("index.html", INDEX), ("init.js", INIT_JS)] {
            assert!(!page.contains("http://") && !page.contains("https://"), "{name} names another site");
        }
        assert!(INIT_JS.contains("validatorUrl: null"));
    }
}
