//! Content listener: serves `<data_dir>/public` (publications are symlinks
//! into immutable trees) with HEAD, Range, ETag and conditional requests,
//! optional directory listings and per-publication access rules.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rr_core::model::Cidr;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::RwLock;
use tokio_util::io::ReaderStream;

use crate::AppState;

/// Access rules of the publications, refreshed from the database.
#[derive(Default)]
pub struct AccessTable {
    /// (publication path, allowed networks, allowed users), longest path first.
    rules: Vec<(String, Vec<Cidr>, Vec<String>)>,
    /// Content user name → argon2 hash.
    users: std::collections::HashMap<String, String>,
    /// SHA-256 of `user:password` → valid until: argon2 runs once per
    /// client and 10 minutes, not on every request. A new table (changed
    /// users or rules) starts empty.
    verified: std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
}

/// Failed basic-auth attempts per source address (doubling lockout, at most
/// 15 minutes).
static CONTENT_LIMITER: std::sync::LazyLock<rr_auth::LoginLimiter> =
    std::sync::LazyLock::new(|| rr_auth::LoginLimiter::new(10, std::time::Duration::from_secs(900)));
const VERIFIED_FOR: std::time::Duration = std::time::Duration::from_secs(600);

pub type SharedAccess = Arc<RwLock<AccessTable>>;

impl AccessTable {
    pub async fn load(ctx: &rr_sync::Context) -> rr_db::Result<Self> {
        let mut rules = Vec::new();
        for r in ctx.db.repositories().await? {
            let Ok(spec) = rr_sync::context::repo_spec(&r) else { continue };
            for p in spec.publications {
                if let Some(a) = p.access {
                    let nets = a.allow.iter().filter_map(|c| Cidr::parse(c).ok()).collect();
                    rules.push((p.path.trim_matches('/').to_string(), nets, a.users));
                }
            }
        }
        rules.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
        let users = ctx.db.content_users().await?.into_iter().collect();
        Ok(Self { rules, users, verified: Default::default() })
    }

    /// Checks access to `rel` (no leading slash).
    fn check(&self, rel: &str, ip: IpAddr, headers: &HeaderMap) -> Result<(), Response> {
        let Some((_, nets, users)) = self.rules.iter().find(|(p, _, _)| {
            rel == p || p.is_empty() || (rel.starts_with(p.as_str()) && rel.as_bytes().get(p.len()) == Some(&b'/'))
        }) else {
            return Ok(());
        };
        if !nets.is_empty() && !nets.iter().any(|n| n.contains(ip)) {
            return Err(StatusCode::FORBIDDEN.into_response());
        }
        if !users.is_empty() {
            let ok = match basic_auth(headers) {
                Some((u, p)) => users.contains(&u) && self.verify(&u, &p, ip)?,
                None => false,
            };
            if !ok {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Basic realm=\"rustyrepo\""))],
                )
                    .into_response());
            }
        }
        Ok(())
    }
}

impl AccessTable {
    /// Checks a content user's password, rate limited per source address.
    fn verify(&self, user: &str, password: &str, ip: IpAddr) -> Result<bool, Response> {
        let key = format!("content:{ip}");
        if let Err(wait) = CONTENT_LIMITER.check(&[&key]) {
            let secs = (wait.as_secs() + 1).to_string();
            return Err((StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, secs)]).into_response());
        }
        let Some(hash) = self.users.get(user) else {
            CONTENT_LIMITER.failed(&[&key]);
            return Ok(false);
        };
        let id = rr_core::Checksum::of(rr_core::ChecksumAlgo::Sha256, format!("{user}:{password}").as_bytes()).value;
        let now = std::time::Instant::now();
        if self.verified.lock().unwrap().get(&id).is_some_and(|until| *until > now) {
            return Ok(true);
        }
        if !crate::auth::verify_password(hash, password) {
            CONTENT_LIMITER.failed(&[&key]);
            return Ok(false);
        }
        CONTENT_LIMITER.succeeded(&[&key]);
        let mut v = self.verified.lock().unwrap();
        if v.len() > 4096 {
            v.retain(|_, until| *until > now);
        }
        v.insert(id, now + VERIFIED_FOR);
        Ok(true)
    }
}

fn basic_auth(headers: &HeaderMap) -> Option<(String, String)> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let b64 = v.strip_prefix("Basic ").or_else(|| v.strip_prefix("basic "))?;
    let raw = crate::auth::base64_decode(b64.trim())?;
    let s = String::from_utf8(raw).ok()?;
    let (u, p) = s.split_once(':')?;
    Some((u.to_string(), p.to_string()))
}

/// Decodes and validates the request path. Rejects `.`/`..` and hidden
/// components, NUL bytes and backslashes.
fn rel_path(uri: &Uri) -> Option<String> {
    let decoded = percent_encoding::percent_decode_str(uri.path()).decode_utf8().ok()?;
    let mut parts = Vec::new();
    for seg in decoded.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg.starts_with('.') || seg.contains('\0') || seg.contains('\\') {
            return None;
        }
        parts.push(seg);
    }
    Some(parts.join("/"))
}

fn content_type(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    match ext {
        "xml" => "application/xml",
        "gz" => "application/gzip",
        "xz" => "application/x-xz",
        "zst" => "application/zstd",
        "bz2" => "application/x-bzip2",
        "rpm" => "application/x-rpm",
        "deb" | "udeb" => "application/vnd.debian.binary-package",
        "asc" | "key" | "txt" => "text/plain; charset=utf-8",
        "json" => "application/json",
        "html" => "text/html; charset=utf-8",
        "gpg" | "sig" => "application/pgp-signature",
        _ => match name {
            "InRelease" | "Release" | "Packages" | "Sources" => "text/plain; charset=utf-8",
            _ => "application/octet-stream",
        },
    }
}

/// Index files change with every snapshot; everything else at a given path
/// is immutable within a publication (checksum-named or versioned).
fn cache_control(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path);
    let mutable = matches!(
        name,
        "repomd.xml"
            | "repomd.xml.asc"
            | "repomd.xml.key"
            | "InRelease"
            | "Release"
            | "Release.gpg"
            | "archive-key.asc"
    ) || (!path.contains("/by-hash/")
        && (name.starts_with("Packages")
            || name.starts_with("Sources")
            || name.starts_with("Contents")
            || name.starts_with("Translation")));
    if mutable { "no-cache" } else { "public, max-age=3600" }
}

fn etag(meta: &std::fs::Metadata) -> String {
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).unwrap_or_default();
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0u64;
    format!("\"{:x}-{:x}-{:x}\"", ino, meta.len(), mtime.as_nanos())
}

fn etag_matches(list: &str, tag: &str) -> bool {
    list.split(',').map(str::trim).any(|t| t == "*" || t.trim_start_matches("W/") == tag)
}

/// Parses a single byte range against `len`. None: ignore the header.
/// Some(Err): unsatisfiable.
fn parse_range(v: &str, len: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = v.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None; // multiple ranges: serve the whole file
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    let r = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 {
            return Some(Err(()));
        }
        (len.saturating_sub(n), len.checked_sub(1)?)
    } else {
        let start: u64 = a.parse().ok()?;
        let end = if b.is_empty() { len.saturating_sub(1) } else { b.parse::<u64>().ok()?.min(len.saturating_sub(1)) };
        if start >= len || start > end {
            return Some(Err(()));
        }
        (start, end)
    };
    Some(Ok(r))
}

pub async fn handler(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let resp = serve(&state, addr, &method, &uri, &headers).await;
    state.metrics.content_response(resp.status(), resp.headers(), method == Method::HEAD);
    resp
}

async fn serve(state: &AppState, addr: SocketAddr, method: &Method, uri: &Uri, headers: &HeaderMap) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET, HEAD")]).into_response();
    }
    let Some(rel) = rel_path(uri) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // Behind a reverse proxy named in `auth.trusted_proxies`, the client is
    // the address the proxy reports.
    let client = state.auth().client_ip(addr.ip(), headers);
    if let Err(r) = state.access.read().await.check(&rel, client, headers) {
        return r;
    }
    let ctx = state.runner.context();
    let public = &ctx.paths.public;
    let full = public.join(&rel);
    let Ok(meta) = tokio::fs::metadata(&full).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // Symlinks must stay inside the publications and their trees.
    match tokio::fs::canonicalize(&full).await {
        Ok(real) if state.serve_roots.iter().any(|r| real.starts_with(r)) => {}
        _ => return StatusCode::NOT_FOUND.into_response(),
    }
    if meta.is_dir() {
        if !uri.path().ends_with('/') {
            let loc = format!("{}/", uri.path());
            return (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, loc)]).into_response();
        }
        if !state.listing() {
            return StatusCode::NOT_FOUND.into_response();
        }
        return listing(&full, uri.path(), method).await;
    }
    serve_file(&full, &rel, &meta, method, headers).await
}

async fn listing(dir: &Path, url_path: &str, method: &Method) -> Response {
    let mut entries: Vec<(String, bool, u64)> = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(e)) = rd.next_entry().await {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(m) = tokio::fs::metadata(e.path()).await else { continue };
            entries.push((name, m.is_dir(), m.len()));
        }
    }
    entries.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let title = esc(url_path);
    let mut html = format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>Index of {title}</title></head>\n<body><h1>Index of {title}</h1>\n<pre>\n"
    );
    if url_path != "/" {
        html.push_str("<a href=\"../\">../</a>\n");
    }
    for (name, is_dir, size) in entries {
        let href: String = percent_encoding::utf8_percent_encode(&name, percent_encoding::NON_ALPHANUMERIC).collect();
        if is_dir {
            html.push_str(&format!("<a href=\"{href}/\">{}/</a>\n", esc(&name)));
        } else {
            html.push_str(&format!(
                "<a href=\"{href}\">{}</a>{:>width$}\n",
                esc(&name),
                size,
                width = 60usize.saturating_sub(name.len()).max(1) + 12
            ));
        }
    }
    html.push_str("</pre></body></html>\n");
    let len = html.len();
    let body = if method == Method::HEAD { Body::empty() } else { Body::from(html) };
    Response::builder()
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CONTENT_LENGTH, len)
        .header(header::CACHE_CONTROL, "no-cache")
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn serve_file(
    full: &PathBuf,
    rel: &str,
    meta: &std::fs::Metadata,
    method: &Method,
    headers: &HeaderMap,
) -> Response {
    let len = meta.len();
    let tag = etag(meta);
    let modified = meta.modified().ok();
    let last_modified = modified.map(httpdate::fmt_http_date);
    let hv = |name: header::HeaderName| headers.get(name).and_then(|v| v.to_str().ok());

    // Conditional requests (RFC 9110 §13.2.2).
    let not_modified = match hv(header::IF_NONE_MATCH) {
        Some(inm) => etag_matches(inm, &tag),
        None => match (hv(header::IF_MODIFIED_SINCE).and_then(|v| httpdate::parse_http_date(v).ok()), modified) {
            (Some(since), Some(m)) => {
                m.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
                    <= since.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
            }
            _ => false,
        },
    };
    let mut b = Response::builder()
        .header(header::ETAG, &tag)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, cache_control(rel));
    if let Some(lm) = &last_modified {
        b = b.header(header::LAST_MODIFIED, lm);
    }
    if not_modified {
        return b.status(StatusCode::NOT_MODIFIED).body(Body::empty()).unwrap_or_default();
    }
    // If-Range: only honour Range if the validator still matches.
    let range_ok = match hv(header::IF_RANGE) {
        None => true,
        Some(v) if v.starts_with('"') || v.starts_with("W/") => v == tag,
        Some(v) => last_modified.as_deref() == Some(v),
    };
    let range = if range_ok { hv(header::RANGE).and_then(|v| parse_range(v, len)) } else { None };
    let (status, start, end) = match range {
        Some(Ok((s, e))) => (StatusCode::PARTIAL_CONTENT, s, e),
        Some(Err(())) => {
            return b
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .body(Body::empty())
                .unwrap_or_default();
        }
        None => (StatusCode::OK, 0, len.saturating_sub(1)),
    };
    let count = if len == 0 { 0 } else { end - start + 1 };
    b = b.status(status).header(header::CONTENT_TYPE, content_type(rel)).header(header::CONTENT_LENGTH, count);
    if status == StatusCode::PARTIAL_CONTENT {
        b = b.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}"));
    }
    if method == Method::HEAD {
        return b.body(Body::empty()).unwrap_or_default();
    }
    let mut file = match tokio::fs::File::open(full).await {
        Ok(f) => f,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    if start > 0 && file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let stream = ReaderStream::with_capacity(file.take(count), 256 * 1024);
    b.body(Body::from_stream(stream)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-9", 100), Some(Ok((0, 9))));
        assert_eq!(parse_range("bytes=90-", 100), Some(Ok((90, 99))));
        assert_eq!(parse_range("bytes=-10", 100), Some(Ok((90, 99))));
        assert_eq!(parse_range("bytes=-200", 100), Some(Ok((0, 99))));
        assert_eq!(parse_range("bytes=50-500", 100), Some(Ok((50, 99))));
        assert_eq!(parse_range("bytes=100-", 100), Some(Err(())));
        assert_eq!(parse_range("bytes=5-1", 100), Some(Err(())));
        assert_eq!(parse_range("bytes=0-1,5-6", 100), None);
        assert_eq!(parse_range("items=0-1", 100), None);
    }

    #[test]
    fn paths() {
        let p = |s: &str| rel_path(&s.parse::<Uri>().unwrap());
        assert_eq!(p("/a/b%20c/d.rpm").as_deref(), Some("a/b c/d.rpm"));
        assert_eq!(p("/").as_deref(), Some(""));
        assert_eq!(p("/a/../etc/passwd"), None);
        assert_eq!(p("/a/%2e%2e/x"), None);
        assert_eq!(p("/a/.hidden"), None);
        assert_eq!(p("/a/%00"), None);
    }

    #[test]
    fn caching() {
        assert_eq!(cache_control("el9/repodata/repomd.xml"), "no-cache");
        assert_eq!(cache_control("el9/repodata/abc-primary.xml.gz"), "public, max-age=3600");
        assert_eq!(cache_control("deb/dists/stable/main/binary-amd64/Packages.xz"), "no-cache");
        assert_eq!(cache_control("deb/dists/stable/main/binary-amd64/by-hash/SHA256/abc"), "public, max-age=3600");
        assert_eq!(content_type("x/InRelease"), "text/plain; charset=utf-8");
        assert_eq!(content_type("x/a.rpm"), "application/x-rpm");
    }
}
