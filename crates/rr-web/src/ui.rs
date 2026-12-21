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
const MARKDOWN_JS: &str = include_str!("../ui/markdown.js");
/// The documentation, readable in the UI (`#/docs`).
const DOCS: &[(&str, &str)] = &[
    ("admin-guide.md", include_str!("../../../docs/admin-guide.md")),
    ("vendor-repositories.md", include_str!("../../../docs/vendor-repositories.md")),
    ("auth.md", include_str!("../../../docs/auth.md")),
    ("security.md", include_str!("../../../docs/security.md")),
    ("migration.md", include_str!("../../../docs/migration.md")),
    ("api.md", include_str!("../../../docs/api.md")),
];
const LOGO: &str = include_str!("../ui/logo.svg");
// Third-party files with their own licences, see ui/assets/README.md.
const FONT_REGULAR: &[u8] = include_bytes!("../ui/assets/din1451alt.ttf");
const FONT_BOLD: &[u8] = include_bytes!("../ui/assets/din1451alt_g.ttf");
const FONT_LICENCE: &str = include_str!("../ui/assets/OFL.txt");
const ASSETS_README: &str = include_str!("../ui/assets/README.md");
const TEX_DARK: &[u8] = include_bytes!("../ui/assets/rust-dark.webp");
const TEX_PLATE: &[u8] = include_bytes!("../ui/assets/rust-plate.webp");
/// Logos of operating systems (see ui/assets/README.md), by file name.
const OS_ICONS: &[(&str, &str)] = &[
    ("almalinux.svg", include_str!("../ui/assets/os/almalinux.svg")),
    ("alpinelinux.svg", include_str!("../ui/assets/os/alpinelinux.svg")),
    ("archlinux.svg", include_str!("../ui/assets/os/archlinux.svg")),
    ("centos.svg", include_str!("../ui/assets/os/centos.svg")),
    ("debian.svg", include_str!("../ui/assets/os/debian.svg")),
    ("fedora.svg", include_str!("../ui/assets/os/fedora.svg")),
    ("generic.svg", include_str!("../ui/assets/os/generic.svg")),
    ("kalilinux.svg", include_str!("../ui/assets/os/kalilinux.svg")),
    ("linux.svg", include_str!("../ui/assets/os/linux.svg")),
    ("linuxmint.svg", include_str!("../ui/assets/os/linuxmint.svg")),
    ("opensuse.svg", include_str!("../ui/assets/os/opensuse.svg")),
    ("proxmox.svg", include_str!("../ui/assets/os/proxmox.svg")),
    ("raspberrypi.svg", include_str!("../ui/assets/os/raspberrypi.svg")),
    ("redhat.svg", include_str!("../ui/assets/os/redhat.svg")),
    ("rockylinux.svg", include_str!("../ui/assets/os/rockylinux.svg")),
    ("suse.svg", include_str!("../ui/assets/os/suse.svg")),
    ("ubuntu.svg", include_str!("../ui/assets/os/ubuntu.svg")),
];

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
        .route("/ui/markdown.js", get(|| async { asset("text/javascript; charset=utf-8", MARKDOWN_JS) }))
        .route("/ui/docs/{name}", get(doc))
        .route("/ui/assets/os/{name}", get(os_icon))
        .route("/ui/{*rest}", get(|| async { (StatusCode::NOT_FOUND, "not found") }))
}

async fn doc(axum::extract::Path(name): axum::extract::Path<String>) -> Response {
    match DOCS.iter().find(|(n, _)| *n == name) {
        Some((_, text)) => asset("text/markdown; charset=utf-8", text),
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

async fn os_icon(axum::extract::Path(name): axum::extract::Path<String>) -> Response {
    match OS_ICONS.iter().find(|(n, _)| *n == name) {
        Some((_, svg)) => {
            let mut r = svg.into_response();
            let h = r.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/svg+xml"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("max-age=86400"));
            r
        }
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    /// Heading anchors the way ui/markdown.js (and GitHub) builds them.
    fn anchors(text: &str) -> HashSet<String> {
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut out = HashSet::new();
        let mut fenced = false;
        for line in text.lines() {
            if line.trim_start().starts_with("```") {
                fenced = !fenced;
                continue;
            }
            let hashes = line.bytes().take_while(|b| *b == b'#').count();
            if fenced || hashes == 0 || hashes > 6 || !line[hashes..].starts_with(' ') {
                continue;
            }
            let base: String = line[hashes..]
                .trim()
                .to_lowercase()
                .chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-'))
                .collect::<String>()
                .trim()
                .replace(' ', "-");
            let n = seen.entry(base.clone()).or_default();
            out.insert(if *n == 0 { base.clone() } else { format!("{base}-{n}") });
            *n += 1;
        }
        out
    }

    /// Every "?" link of the UI points at a chapter that exists.
    #[test]
    fn help_links_point_at_chapters() {
        let table = APP_JS.split_once("const HELP = {").expect("HELP table").1.split_once("};").unwrap().0;
        let mut checked = 0;
        for line in table.lines().filter(|l| l.contains('[')) {
            let parts: Vec<&str> = line.split('\'').collect();
            let (doc, anchor) = (parts[1], parts[3]);
            let text = DOCS
                .iter()
                .find(|(n, _)| n.strip_suffix(".md") == Some(doc))
                .unwrap_or_else(|| panic!("no document {doc}"))
                .1;
            assert!(anchors(text).contains(anchor), "{doc}.md has no chapter #{anchor}");
            checked += 1;
        }
        assert!(checked > 10);
    }

    /// Links between the documents resolve as well.
    #[test]
    fn links_between_documents_resolve() {
        for (name, text) in DOCS {
            for part in text.split("](").skip(1) {
                let target = part.split(')').next().unwrap_or_default();
                let (file, anchor) = match target.split_once('#') {
                    Some((f, a)) => (f, Some(a)),
                    None => (target, None),
                };
                if target.contains("://") || !(file.is_empty() || file.ends_with(".md")) || file.contains('/') {
                    continue;
                }
                let doc =
                    if file.is_empty() { Some(*text) } else { DOCS.iter().find(|(n, _)| *n == file).map(|(_, t)| *t) };
                let Some(doc) = doc else { continue };
                if let Some(a) = anchor {
                    assert!(anchors(doc).contains(a), "{name}: link to {target} has no target");
                }
            }
        }
    }
}
