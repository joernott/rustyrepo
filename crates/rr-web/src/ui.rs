//! The web UI (admin listener, `/ui/`): static files compiled into the
//! binary. The UI is a client of the REST API with a session cookie, so the
//! API's authorisation applies unchanged; these files contain no data.

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;

use crate::AppState;

const INDEX: &str = include_str!("../ui/index.html");
const APP_JS: &str = include_str!("../ui/app.js");
const APP_CSS: &str = include_str!("../ui/app.css");
const THEME_JS: &str = include_str!("../ui/theme.js");
const LOGO: &str = include_str!("../ui/logo.svg");
// Third-party files with their own licences, see ui/assets/README.md.
const FONT_REGULAR: &[u8] = include_bytes!("../ui/assets/din1451alt.ttf");
const FONT_BOLD: &[u8] = include_bytes!("../ui/assets/din1451alt_g.ttf");
const FONT_LICENCE: &str = include_str!("../ui/assets/OFL.txt");
const ASSETS_README: &str = include_str!("../ui/assets/README.md");
const TEX_DARK: &[u8] = include_bytes!("../ui/assets/rust-dark.webp");
const TEX_PLATE: &[u8] = include_bytes!("../ui/assets/rust-plate.webp");

/// No inline scripts or styles, no third-party origins, no framing.
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
                   font-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; \
                   base-uri 'none'";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(|| async { Redirect::to("/ui/") }))
        .route("/ui", get(|| async { Redirect::to("/ui/") }))
        .route("/ui/", get(|| async { asset("text/html; charset=utf-8", INDEX) }))
        .route("/ui/app.js", get(|| async { asset("text/javascript; charset=utf-8", APP_JS) }))
        .route("/ui/app.css", get(|| async { asset("text/css; charset=utf-8", APP_CSS) }))
        .route("/ui/theme.js", get(|| async { asset("text/javascript; charset=utf-8", THEME_JS) }))
        .route("/ui/logo.svg", get(|| async { asset("image/svg+xml", LOGO) }))
        .route("/ui/assets/din1451alt.ttf", get(|| async { binary("font/ttf", FONT_REGULAR) }))
        .route("/ui/assets/din1451alt_g.ttf", get(|| async { binary("font/ttf", FONT_BOLD) }))
        .route("/ui/assets/OFL.txt", get(|| async { asset("text/plain; charset=utf-8", FONT_LICENCE) }))
        .route("/ui/assets/README.md", get(|| async { asset("text/plain; charset=utf-8", ASSETS_README) }))
        .route("/ui/assets/rust-dark.webp", get(|| async { binary("image/webp", TEX_DARK) }))
        .route("/ui/assets/rust-plate.webp", get(|| async { binary("image/webp", TEX_PLATE) }))
        .route("/ui/{*rest}", get(|| async { (StatusCode::NOT_FOUND, "not found") }))
}

fn asset(content_type: &'static str, body: &'static str) -> Response {
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    // Small files, fetched again each time so an upgrade is picked up at once.
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

/// Fonts and textures: larger and they change rarely, so browsers may keep
/// them for a day.
fn binary(content_type: &'static str, body: &'static [u8]) -> Response {
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("max-age=86400"));
    r
}

/// Added to every response of the admin listener.
pub async fn security_headers(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::HeaderName::from_static("cross-origin-opener-policy"), HeaderValue::from_static("same-origin"));
    r
}
