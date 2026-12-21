//! HTTP(S) transport: concurrency, retries with backoff, mirror failover,
//! resume via Range requests, bandwidth limit, basic/bearer auth and TLS
//! client certificates.

use std::sync::{Arc, Once};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::StatusCode;
use reqwest::header::{CONTENT_RANGE, RANGE};
use rr_core::model::RemoteSpec;
use rr_store::{BlobStore, StoreError};
use tracing::{debug, warn};

use crate::limit::RateLimiter;
use crate::mirrorlist::{parse_metalink, parse_mirrorlist};
use crate::{
    Credentials, FetchError, FetchResult, FileReq, Outcome, Progress, Transport, TransportOptions, backoff, redact_url,
};

static CRYPTO: Once = Once::new();

/// Installs the ring crypto provider for rustls (once per process).
///
/// ring builds without cmake for all musl targets. rustls marks it deprecated
/// because it lacks post-quantum key exchange; switching to aws-lc-rs is
/// tracked in the implementation plan (phase 7).
#[allow(deprecated)]
pub fn init_crypto() {
    CRYPTO.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

pub struct HttpTransport {
    client: reqwest::Client,
    bases: Vec<String>,
    creds: Credentials,
    opts: TransportOptions,
    limiter: Option<Arc<RateLimiter>>,
}

fn with_slash(u: &str) -> String {
    if u.ends_with('/') { u.to_string() } else { format!("{u}/") }
}

impl HttpTransport {
    pub async fn new(spec: &RemoteSpec, opts: TransportOptions, creds: Credentials) -> Result<Self, FetchError> {
        init_crypto();
        let mut b = reqwest::Client::builder()
            .user_agent(&opts.user_agent)
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(opts.timeout)
            .pool_max_idle_per_host(opts.downloads.max(4));
        if let Some(p) = &spec.proxy {
            b = b.proxy(reqwest::Proxy::all(p).map_err(|e| FetchError::Config(format!("proxy: {e}")))?);
        }
        if let Some(tls) = &spec.tls {
            let read = |p: &std::path::Path| {
                std::fs::read(p).map_err(|e| FetchError::Config(format!("cannot read {}: {e}", p.display())))
            };
            if let Some(ca) = &tls.ca_cert {
                for c in reqwest::Certificate::from_pem_bundle(&read(ca)?)
                    .map_err(|e| FetchError::Config(format!("CA certificate: {e}")))?
                {
                    b = b.add_root_certificate(c);
                }
            }
            match (&tls.client_cert, &tls.client_key) {
                (Some(cert), Some(key)) => {
                    let mut pem = read(cert)?;
                    pem.push(b'\n');
                    pem.extend(read(key)?);
                    let id = reqwest::Identity::from_pem(&pem)
                        .map_err(|e| FetchError::Config(format!("client certificate: {e}")))?;
                    b = b.identity(id);
                }
                (None, None) => {}
                _ => return Err(FetchError::Config("client_cert and client_key must be given together".into())),
            }
        }
        let client = b.build().map_err(|e| FetchError::Config(format!("HTTP client: {e}")))?;
        let mut t = Self {
            client,
            bases: vec![with_slash(&spec.url)],
            creds,
            limiter: opts.bandwidth_limit.map(|l| Arc::new(RateLimiter::new(l))),
            opts,
        };
        t.bases.extend(spec.mirrors.iter().map(|m| with_slash(m)));
        if let Some(ml) = &spec.mirrorlist {
            match t.get_text(ml).await {
                Ok(text) => t.bases.extend(parse_mirrorlist(&text)),
                Err(e) => warn!("mirrorlist {}: {e}", redact_url(ml)),
            }
        }
        if let Some(ml) = &spec.metalink {
            match t.get_text(ml).await {
                Ok(text) => t.bases.extend(parse_metalink(&text)),
                Err(e) => warn!("metalink {}: {e}", redact_url(ml)),
            }
        }
        t.bases.dedup();
        Ok(t)
    }

    /// Mirror lists and metalinks: at most 1 MiB.
    async fn get_text(&self, url: &str) -> Result<String, String> {
        const MAX: usize = 1 << 20;
        let r = self.auth(self.client.get(url)).send().await.map_err(|e| e.to_string())?;
        if !r.status().is_success() {
            return Err(format!("HTTP {}", r.status()));
        }
        let mut out = Vec::new();
        let mut stream = r.bytes_stream();
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk.map_err(|e| e.to_string())?);
            if out.len() > MAX {
                return Err(format!("larger than {MAX} bytes"));
            }
        }
        String::from_utf8(out).map_err(|_| "not UTF-8".to_string())
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.creds {
            Credentials::None => rb,
            Credentials::Basic { username, password } => rb.basic_auth(username, Some(password)),
            Credentials::Bearer(t) => rb.bearer_auth(t),
        }
    }

    pub fn bases(&self) -> &[String] {
        &self.bases
    }

    /// One attempt against one base URL.
    async fn attempt(
        &self,
        base: &str,
        req: &FileReq,
        store: &dyn BlobStore,
        progress: &Progress,
        resume_key: Option<&str>,
    ) -> Attempt {
        let url = format!("{base}{}", req.path);
        let mut writer = match store.writer(&req.expect, resume_key).await {
            Ok(w) => w,
            Err(e) => return Attempt::Fatal(FetchError::Store(e)),
        };
        let offset = writer.written();
        let mut rb = self.auth(self.client.get(&url));
        if offset > 0 {
            rb = rb.header(RANGE, format!("bytes={offset}-"));
        }
        let resp = match rb.send().await {
            Ok(r) => r,
            Err(e) => {
                writer.suspend().await;
                return Attempt::Transient(format!("{}: {e}", redact_url(&url)));
            }
        };
        let status = resp.status();
        match status {
            StatusCode::OK if offset > 0 => {
                // Server ignored the Range header: start over.
                writer.abort().await;
                writer = match store.writer(&req.expect, None).await {
                    Ok(w) => w,
                    Err(e) => return Attempt::Fatal(FetchError::Store(e)),
                };
            }
            StatusCode::OK => {}
            StatusCode::PARTIAL_CONTENT if offset > 0 => {
                let ok = resp
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.starts_with(&format!("bytes {offset}-")));
                if !ok {
                    writer.abort().await;
                    return Attempt::Transient(format!("{}: unexpected Content-Range", redact_url(&url)));
                }
            }
            StatusCode::RANGE_NOT_SATISFIABLE if offset > 0 => {
                // Probably already complete; verification decides.
                return match writer.commit(&req.expect).await {
                    Ok(info) => Attempt::Done(Outcome::Stored(info)),
                    Err(e) => Attempt::Transient(format!("{}: resumed data invalid: {e}", redact_url(&url))),
                };
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::GONE => {
                writer.abort().await;
                return Attempt::Inaccessible(status.as_u16());
            }
            s => {
                writer.suspend().await;
                return Attempt::Transient(format!("{}: HTTP {s}", redact_url(&url)));
            }
        }
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(bytes) => {
                    if let Some(l) = &self.limiter {
                        l.acquire(bytes.len()).await;
                    }
                    if let Err(e) = writer.write(&bytes).await {
                        writer.abort().await;
                        // More data than announced: like a checksum mismatch.
                        return if e.is_verification() {
                            Attempt::Verification(e)
                        } else {
                            Attempt::Fatal(FetchError::Store(e))
                        };
                    }
                    progress.add_bytes(bytes.len() as u64);
                }
                Err(e) => {
                    writer.suspend().await;
                    return Attempt::Transient(format!("{}: {e}", redact_url(&url)));
                }
            }
        }
        match writer.commit(&req.expect).await {
            Ok(info) => Attempt::Done(Outcome::Stored(info)),
            Err(e) if e.is_verification() => Attempt::Verification(e),
            Err(e) => Attempt::Fatal(FetchError::Store(e)),
        }
    }
}

enum Attempt {
    Done(Outcome),
    Inaccessible(u16),
    Transient(String),
    Verification(StoreError),
    Fatal(FetchError),
}

#[async_trait]
impl Transport for HttpTransport {
    fn describe(&self) -> String {
        let extra = self.bases.len() - 1;
        let base = redact_url(&self.bases[0]);
        if extra > 0 { format!("{base} (+{extra} mirrors)") } else { base }
    }

    async fn fetch(&self, req: &FileReq, store: &dyn BlobStore, progress: &Progress) -> FetchResult {
        // Only large, verifiable files are resumed across attempts.
        let resume_key = req.expect.checksum.as_ref().map(|c| format!("{}|{c}", req.path));
        let n = self.bases.len();
        let mut inaccessible: Option<u16> = None;
        let mut last_err = String::new();
        let mut verification: Option<StoreError> = None;
        let mut mirror = 0usize;
        for attempt in 0..=self.opts.retries {
            let base = &self.bases[mirror % n];
            match self.attempt(base, req, store, progress, resume_key.as_deref()).await {
                Attempt::Done(o) => return Ok(o),
                Attempt::Fatal(e) => return Err(e),
                Attempt::Inaccessible(code) => {
                    // A 404 on one mirror may be mirror lag: try the others first.
                    inaccessible = Some(code);
                    mirror += 1;
                    if mirror >= n {
                        return Ok(Outcome::Inaccessible {
                            status: Some(code),
                            reason: StatusCode::from_u16(code)
                                .ok()
                                .and_then(|s| s.canonical_reason())
                                .unwrap_or("refused")
                                .to_string(),
                        });
                    }
                    continue;
                }
                Attempt::Transient(msg) => {
                    debug!(path = %req.path, attempt, "transient error: {msg}");
                    last_err = msg;
                }
                Attempt::Verification(e) => {
                    debug!(path = %req.path, attempt, "verification failed: {e}");
                    verification = Some(e);
                }
            }
            if attempt < self.opts.retries {
                progress.retries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                mirror += 1;
                tokio::time::sleep(backoff(self.opts.backoff, attempt)).await;
            }
        }
        let _ = inaccessible;
        if let Some(e) = verification
            && last_err.is_empty()
        {
            return Err(FetchError::Verification { path: req.path.to_string(), source: e });
        }
        Err(FetchError::Transient { path: req.path.to_string(), message: last_err })
    }

    async fn fetch_many(
        &self,
        reqs: Vec<FileReq>,
        store: Arc<dyn BlobStore>,
        progress: Arc<Progress>,
    ) -> Vec<(FileReq, FetchResult)> {
        let n = self.opts.downloads;
        futures_util::stream::iter(reqs)
            .map(|r| {
                let store = store.clone();
                let progress = progress.clone();
                async move {
                    let res = self.fetch(&r, store.as_ref(), &progress).await;
                    match &res {
                        Ok(_) => progress.files_done.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                        Err(_) => progress.files_failed.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                    };
                    (r, res)
                }
            })
            .buffer_unordered(n)
            .collect()
            .await
    }
}

#[cfg(test)]
mod tests {
    use rr_core::{Checksum, ChecksumAlgo, RelPath};
    use rr_store::{Expect, LocalStore};
    use rr_testkit::http::{Fault, Rule, TestServer};

    use super::*;

    fn spec(url: &str) -> RemoteSpec {
        toml::from_str(&format!("name = \"r\"\ntype = \"rpm\"\nurl = \"{url}\"\n")).unwrap()
    }

    fn opts() -> TransportOptions {
        let mut o = TransportOptions::from_spec(&spec("http://x/"), &Default::default());
        o.backoff = Duration::from_millis(10);
        o.retries = 3;
        o
    }

    fn file_req(name: &str) -> FileReq {
        let data = std::fs::read(rr_testkit::fixture("rpm/v1").join(name)).unwrap();
        FileReq::new(
            RelPath::new(name).unwrap(),
            Expect::new(Some(data.len() as u64), Some(Checksum::of(ChecksumAlgo::Sha256, &data))),
        )
    }

    fn store() -> (tempfile::TempDir, Arc<LocalStore>) {
        let d = tempfile::tempdir().unwrap();
        let s = LocalStore::new(&d.path().join("pool"), &d.path().join("tmp")).unwrap();
        (d, Arc::new(s))
    }

    #[tokio::test]
    async fn fetches_with_auth_and_classifies() {
        let srv = TestServer::start(rr_testkit::fixture("rpm/v1")).await;
        srv.require_basic_auth("acme", "pw");
        srv.add_rule(Rule::new("Packages/secret-*", Fault::Status(403)));
        let (_d, s) = store();
        let p = Progress::default();
        let creds = Credentials::Basic { username: "acme".into(), password: "pw".into() };
        let t = HttpTransport::new(&spec(&srv.url()), opts(), creds).await.unwrap();
        let ok = t.fetch(&file_req("Packages/hello-1.0-1.noarch.rpm"), s.as_ref(), &p).await.unwrap();
        assert!(matches!(ok, Outcome::Stored(_)));
        let denied = t.fetch(&file_req("Packages/secret-tool-3.0-1.x86_64.rpm"), s.as_ref(), &p).await.unwrap();
        assert_eq!(denied, Outcome::Inaccessible { status: Some(403), reason: "Forbidden".into() });

        let bad = HttpTransport::new(&spec(&srv.url()), opts(), Credentials::None).await.unwrap();
        let r = bad.fetch(&file_req("Packages/hello-1.0-1.noarch.rpm"), s.as_ref(), &p).await.unwrap();
        assert!(matches!(r, Outcome::Inaccessible { status: Some(401), .. }));
    }

    #[tokio::test]
    async fn retries_resumes_and_verifies() {
        let srv = TestServer::start(rr_testkit::fixture("rpm/v1")).await;
        let (_d, s) = store();
        let p = Progress::default();
        let t = HttpTransport::new(&spec(&srv.url()), opts(), Credentials::None).await.unwrap();

        // A large file truncated once is resumed with a Range request.
        let big_dir = tempfile::tempdir().unwrap();
        let big: Vec<u8> = (0..4_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        std::fs::write(big_dir.path().join("big.iso"), &big).unwrap();
        let big_srv = TestServer::start(big_dir.path()).await;
        big_srv.add_rule(Rule::new("big.iso", Fault::Truncate(1_500_000)).times(1));
        let tb = HttpTransport::new(&spec(&big_srv.url()), opts(), Credentials::None).await.unwrap();
        let big_req = FileReq::new(
            RelPath::new("big.iso").unwrap(),
            Expect::new(Some(big.len() as u64), Some(Checksum::of(ChecksumAlgo::Sha256, &big))),
        );
        let r = tb.fetch(&big_req, s.as_ref(), &p).await.unwrap();
        assert!(matches!(r, Outcome::Stored(_)));
        let log = big_srv.request_log();
        assert_eq!(log.len(), 2, "{log:?}");
        assert!(log[1].contains("[bytes=") && !log[1].contains("[bytes=0-]"), "{log:?}");

        // A small truncated file is simply fetched again.
        srv.add_rule(Rule::new("Packages/world-*", Fault::Truncate(2000)).times(1));
        let r = t.fetch(&file_req("Packages/world-2.0-1.noarch.rpm"), s.as_ref(), &p).await.unwrap();
        assert!(matches!(r, Outcome::Stored(_)));

        // 503 twice, then fine.
        srv.add_rule(Rule::new("Packages/hello-1.1*", Fault::Status(503)).times(2));
        let r = t.fetch(&file_req("Packages/hello-1.1-1.noarch.rpm"), s.as_ref(), &p).await.unwrap();
        assert!(matches!(r, Outcome::Stored(_)));
        assert_eq!(srv.hits("Packages/hello-1.1-1.noarch.rpm"), 3);

        // Always corrupt: verification error after retries, nothing stored.
        srv.add_rule(Rule::new("Packages/foo-*", Fault::Corrupt));
        let e = t.fetch(&file_req("Packages/foo-1.0-1.aarch64.rpm"), s.as_ref(), &p).await.unwrap_err();
        assert!(matches!(e, FetchError::Verification { .. }), "{e}");

        // Always 500: transient error.
        srv.add_rule(Rule::new("repodata/repomd.xml", Fault::Status(500)));
        let req = FileReq::new(RelPath::new("repodata/repomd.xml").unwrap(), Expect::none());
        assert!(matches!(t.fetch(&req, s.as_ref(), &p).await, Err(FetchError::Transient { .. })));
        assert!(p.retries.load(std::sync::atomic::Ordering::Relaxed) >= 5);
    }

    #[tokio::test]
    async fn fails_over_to_mirror() {
        let good = TestServer::start(rr_testkit::fixture("rpm/v1")).await;
        let broken = TestServer::start(rr_testkit::fixture("rpm/v1")).await;
        broken.add_rule(Rule::new("*", Fault::Status(404)));
        let mut sp = spec(&broken.url());
        sp.mirrors = vec![good.url()];
        let (_d, s) = store();
        let t = HttpTransport::new(&sp, opts(), Credentials::None).await.unwrap();
        let r = t.fetch(&file_req("Packages/hello-1.0-1.noarch.rpm"), s.as_ref(), &Progress::default()).await.unwrap();
        assert!(matches!(r, Outcome::Stored(_)));
        assert_eq!(t.describe(), format!("{} (+1 mirrors)", broken.url()));
    }

    #[tokio::test]
    async fn fetch_many_concurrently() {
        let srv = TestServer::start(rr_testkit::fixture("rpm/v1")).await;
        let (_d, s) = store();
        let t = HttpTransport::new(&spec(&srv.url()), opts(), Credentials::None).await.unwrap();
        let names = [
            "Packages/hello-1.0-1.noarch.rpm",
            "Packages/hello-1.1-1.noarch.rpm",
            "Packages/world-2.0-1.noarch.rpm",
            "Packages/foo-1.0-1.aarch64.rpm",
        ];
        let p = Arc::new(Progress::default());
        let res = t.fetch_many(names.iter().map(|n| file_req(n)).collect(), s.clone(), p.clone()).await;
        assert_eq!(res.len(), 4);
        assert!(res.iter().all(|(_, r)| matches!(r, Ok(Outcome::Stored(_)))));
        assert_eq!(p.snapshot().0, 4);
    }
}
