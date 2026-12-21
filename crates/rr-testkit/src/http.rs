//! A static file server for tests that can misbehave on purpose.
//!
//! ```ignore
//! let srv = TestServer::start(fixture("rpm/v1")).await;
//! srv.require_basic_auth("acme", "secret");
//! srv.add_rule(Rule::new("Packages/secret-*", Fault::Status(403)));
//! ```

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::Response;
use base64::Engine;
use bytes::Bytes;

#[derive(Debug, Clone)]
pub enum Fault {
    /// Answer with this status code and an empty body.
    Status(u16),
    /// Wait before answering.
    Delay(Duration),
    /// Send only this many bytes of the body, then break the connection.
    Truncate(usize),
    /// Flip a byte in the body (checksum mismatch).
    Corrupt,
    /// Ignore Range requests (always answer 200 with the full body).
    IgnoreRange,
    /// Answer 200 with an endless body (hostile upstream), whether the file
    /// exists or not; no Content-Length.
    Endless,
    /// Append this many bytes to the body (more than the metadata says).
    Pad(usize),
}

#[derive(Debug, Clone)]
pub struct Rule {
    /// Glob on the request path without leading slash (`*` matches anything).
    pub pattern: String,
    pub fault: Fault,
    /// Apply the rule only this many times (None = always).
    pub times: Option<u32>,
}

impl Rule {
    pub fn new(pattern: &str, fault: Fault) -> Self {
        Self { pattern: pattern.to_string(), fault, times: None }
    }
    pub fn times(mut self, n: u32) -> Self {
        self.times = Some(n);
        self
    }
}

#[derive(Default)]
struct Inner {
    root: PathBuf,
    rules: Vec<Rule>,
    auth: Option<String>,
    hits: HashMap<String, u32>,
    log: Vec<String>,
}

#[derive(Clone)]
pub struct TestServer {
    pub addr: SocketAddr,
    inner: Arc<Mutex<Inner>>,
    _shutdown: Arc<tokio::sync::oneshot::Sender<()>>,
}

impl TestServer {
    /// Serves `root` on a random local port.
    pub async fn start(root: impl Into<PathBuf>) -> Self {
        let inner = Arc::new(Mutex::new(Inner { root: root.into(), ..Default::default() }));
        let app = Router::new().fallback(handle).with_state(inner.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Self { addr, inner, _shutdown: Arc::new(tx) }
    }

    /// Base URL with trailing slash.
    pub fn url(&self) -> String {
        format!("http://{}/", self.addr)
    }

    /// Serves a different directory from now on (simulates an upstream update).
    pub fn set_root(&self, root: impl Into<PathBuf>) {
        self.inner.lock().unwrap().root = root.into();
    }

    pub fn require_basic_auth(&self, user: &str, password: &str) {
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
        self.inner.lock().unwrap().auth = Some(format!("Basic {token}"));
    }

    pub fn add_rule(&self, rule: Rule) {
        self.inner.lock().unwrap().rules.push(rule);
    }

    pub fn clear_rules(&self) {
        self.inner.lock().unwrap().rules.clear();
    }

    /// Number of requests for a path (without leading slash).
    pub fn hits(&self, path: &str) -> u32 {
        self.inner.lock().unwrap().hits.get(path).copied().unwrap_or(0)
    }

    /// Total number of requests whose path matches a glob.
    pub fn hits_matching(&self, pattern: &str) -> u32 {
        let i = self.inner.lock().unwrap();
        i.hits.iter().filter(|(p, _)| glob_match(pattern, p)).map(|(_, n)| n).sum()
    }

    /// All requests so far as `METHOD path [range]`.
    pub fn request_log(&self) -> Vec<String> {
        self.inner.lock().unwrap().log.clone()
    }

    pub fn reset_counters(&self) {
        let mut i = self.inner.lock().unwrap();
        i.hits.clear();
        i.log.clear();
    }
}

/// Simple glob: `*` matches any sequence (including `/`), `?` one character.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    fn rec(p: &[u8], t: &[u8]) -> bool {
        match (p.first(), t.first()) {
            (None, None) => true,
            (Some(b'*'), _) => rec(&p[1..], t) || (!t.is_empty() && rec(p, &t[1..])),
            (Some(b'?'), Some(_)) => rec(&p[1..], &t[1..]),
            (Some(a), Some(b)) if a == b => rec(&p[1..], &t[1..]),
            _ => false,
        }
    }
    rec(pattern.as_bytes(), text.as_bytes())
}

fn status(code: StatusCode) -> Response {
    Response::builder().status(code).body(Body::empty()).unwrap()
}

async fn handle(State(inner): State<Arc<Mutex<Inner>>>, method: Method, uri: Uri, headers: HeaderMap) -> Response {
    let path = percent_decode(uri.path().trim_start_matches('/'));
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).map(str::to_string);

    let (root, faults, auth_ok) = {
        let mut i = inner.lock().unwrap();
        *i.hits.entry(path.clone()).or_default() += 1;
        let entry = format!("{method} {path}{}", range.as_deref().map(|r| format!(" [{r}]")).unwrap_or_default());
        i.log.push(entry);
        let auth_ok = match &i.auth {
            None => true,
            Some(expected) => headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) == Some(expected),
        };
        let mut faults = Vec::new();
        for r in &mut i.rules {
            if glob_match(&r.pattern, &path) && r.times != Some(0) {
                faults.push(r.fault.clone());
                if let Some(n) = &mut r.times {
                    *n -= 1;
                }
            }
        }
        (i.root.clone(), faults, auth_ok)
    };

    if !auth_ok {
        return Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(header::WWW_AUTHENTICATE, "Basic realm=\"test\"")
            .body(Body::empty())
            .unwrap();
    }
    let mut ignore_range = false;
    let mut truncate = None;
    let mut corrupt = false;
    let mut pad = 0;
    for f in &faults {
        match f {
            Fault::Status(c) => return status(StatusCode::from_u16(*c).unwrap()),
            Fault::Delay(d) => tokio::time::sleep(*d).await,
            Fault::Truncate(n) => truncate = Some(*n),
            Fault::Corrupt => corrupt = true,
            Fault::IgnoreRange => ignore_range = true,
            Fault::Pad(n) => pad = *n,
            Fault::Endless => {
                let chunk = Bytes::from(vec![b'x'; 64 * 1024]);
                let stream = futures_util::stream::repeat_with(move || Ok::<Bytes, std::io::Error>(chunk.clone()));
                return Response::builder().status(StatusCode::OK).body(Body::from_stream(stream)).unwrap();
            }
        }
    }

    if path.split('/').any(|c| c == "..") {
        return status(StatusCode::BAD_REQUEST);
    }
    let file = root.join(&path);
    let Ok(meta) = tokio::fs::metadata(&file).await else { return status(StatusCode::NOT_FOUND) };
    if !meta.is_file() {
        return status(StatusCode::NOT_FOUND);
    }
    let etag = format!(
        "\"{}-{}\"",
        meta.len(),
        meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos())
    );
    if headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) == Some(etag.as_str()) {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, &etag)
            .body(Body::empty())
            .unwrap();
    }
    let mut data = match tokio::fs::read(&file).await {
        Ok(d) => d,
        Err(_) => return status(StatusCode::INTERNAL_SERVER_ERROR),
    };
    if corrupt && !data.is_empty() {
        let mid = data.len() / 2;
        data[mid] ^= 0xff;
    }
    data.resize(data.len() + pad, b'x');
    let total = data.len();
    let mut code = StatusCode::OK;
    let mut builder = Response::builder().header(header::ETAG, &etag).header(header::ACCEPT_RANGES, "bytes");
    if let Some(r) = range.filter(|_| !ignore_range)
        && let Some(start) = r.strip_prefix("bytes=").and_then(|s| s.strip_suffix('-')).and_then(|s| s.parse().ok())
    {
        let start: usize = start;
        if start >= total {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{total}"))
                .body(Body::empty())
                .unwrap();
        }
        builder = builder.header(header::CONTENT_RANGE, format!("bytes {start}-{}/{total}", total - 1));
        data = data[start..].to_vec();
        code = StatusCode::PARTIAL_CONTENT;
    }
    let len = data.len();
    builder = builder.status(code).header(header::CONTENT_LENGTH, len);
    if method == Method::HEAD {
        return builder.body(Body::empty()).unwrap();
    }
    let body = match truncate {
        Some(n) if n < len => {
            let head = Bytes::from(data[..n].to_vec());
            let stream = futures_util::stream::iter(vec![
                Ok::<Bytes, std::io::Error>(head),
                Err(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "truncated by test")),
            ]);
            Body::from_stream(stream)
        }
        _ => Body::from(data),
    };
    builder.body(body).unwrap()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globbing() {
        assert!(glob_match("Packages/secret-*", "Packages/secret-tool-3.0-1.x86_64.rpm"));
        assert!(glob_match("*.rpm", "a/b.rpm"));
        assert!(!glob_match("*.rpm", "a/b.rpm.asc"));
        assert!(glob_match("repodata/repomd.xml", "repodata/repomd.xml"));
    }

    #[tokio::test]
    #[allow(deprecated)]
    async fn serves_with_faults() {
        // reqwest may be built with `rustls-no-provider` (feature unification).
        let _ = rustls::crypto::ring::default_provider().install_default();
        let srv = TestServer::start(crate::fixture("rpm/v1")).await;
        let c = reqwest::Client::new();
        let u = |p: &str| format!("{}{p}", srv.url());

        let r = c.get(u("repodata/repomd.xml")).send().await.unwrap();
        assert_eq!(r.status(), 200);
        let etag = r.headers()["etag"].to_str().unwrap().to_string();
        let r = c.get(u("repodata/repomd.xml")).header("If-None-Match", &etag).send().await.unwrap();
        assert_eq!(r.status(), 304);

        let r = c.get(u("repodata/repomd.xml")).header("Range", "bytes=10-").send().await.unwrap();
        assert_eq!(r.status(), 206);

        srv.require_basic_auth("acme", "pw");
        assert_eq!(c.get(u("repodata/repomd.xml")).send().await.unwrap().status(), 401);
        let r = c.get(u("repodata/repomd.xml")).basic_auth("acme", Some("pw")).send().await.unwrap();
        assert_eq!(r.status(), 200);

        srv.add_rule(Rule::new("Packages/secret-*", Fault::Status(403)));
        let r = c.get(u("Packages/secret-tool-3.0-1.x86_64.rpm")).basic_auth("acme", Some("pw")).send().await.unwrap();
        assert_eq!(r.status(), 403);

        srv.add_rule(Rule::new("Packages/hello-1.0*", Fault::Truncate(100)).times(1));
        let r = c.get(u("Packages/hello-1.0-1.noarch.rpm")).basic_auth("acme", Some("pw")).send().await;
        let failed = match r {
            Err(_) => true,
            Ok(r) => r.bytes().await.is_err(),
        };
        assert!(failed, "truncated body must fail");
        let r = c.get(u("Packages/hello-1.0-1.noarch.rpm")).basic_auth("acme", Some("pw")).send().await.unwrap();
        assert!(r.bytes().await.is_ok(), "rule applies only once");

        assert_eq!(srv.hits("Packages/hello-1.0-1.noarch.rpm"), 2);
        assert_eq!(c.get(u("../etc/passwd")).send().await.unwrap().status().as_u16() / 100, 4);
    }
}
