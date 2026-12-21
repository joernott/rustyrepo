//! rsync transport (concept §4.3). Runs the system `rsync` binary.
//!
//! Each remote has a persistent staging directory so that rsync's quick check
//! and delta transfer work across runs. Requested files are transferred with
//! `--files-from`, verified, and hardlinked into the pool (no copy). rsync
//! replaces files via temp file + rename, so pool blobs (which share inodes
//! with staging files) are never modified in place. `--inplace`, `--append`
//! and `--perms` are therefore never used.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use async_trait::async_trait;
use rr_core::RelPath;
use rr_core::model::RemoteSpec;
use rr_store::{BlobStore, IngestMode, StoreError};
use tokio::process::Command;
use tracing::{debug, info, warn};

use crate::{Credentials, FetchError, FetchResult, FileReq, Outcome, Progress, Transport, TransportOptions, backoff};

pub struct RsyncTransport {
    /// Source with trailing slash: `rsync://[user@]host/module/path/` or `user@host:/path/`.
    source: String,
    /// Display form without user names.
    display: String,
    daemon: bool,
    staging: PathBuf,
    password: Option<String>,
    ssh_command: Option<String>,
    opts: TransportOptions,
}

impl std::fmt::Debug for RsyncTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RsyncTransport").field("source", &self.display).finish_non_exhaustive()
    }
}

/// How a missing file was reported by rsync.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Missing {
    Inaccessible(String),
}

impl RsyncTransport {
    pub fn new(
        spec: &RemoteSpec,
        opts: TransportOptions,
        creds: Credentials,
        staging: PathBuf,
    ) -> Result<Self, FetchError> {
        let url = url::Url::parse(&spec.url).map_err(|e| FetchError::Config(format!("URL: {e}")))?;
        let host = url.host_str().ok_or_else(|| FetchError::Config("URL without host".into()))?;
        let mut path = url.path().to_string();
        if !path.ends_with('/') {
            path.push('/');
        }
        std::fs::create_dir_all(&staging)
            .map_err(|e| FetchError::Config(format!("staging {}: {e}", staging.display())))?;
        let (user, password) = match creds {
            Credentials::None => ((!url.username().is_empty()).then(|| url.username().to_string()), None),
            Credentials::Basic { username, password } => (Some(username), Some(password)),
            Credentials::Bearer(_) => return Err(FetchError::Config("rsync does not support bearer tokens".into())),
        };
        let user_prefix = user.as_ref().map(|u| format!("{u}@")).unwrap_or_default();
        match url.scheme() {
            "rsync" => {
                let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
                Ok(Self {
                    source: format!("rsync://{user_prefix}{host}{port}{path}"),
                    display: format!("rsync://{host}{port}{path}"),
                    daemon: true,
                    staging,
                    password,
                    ssh_command: None,
                    opts,
                })
            }
            "ssh" => {
                if password.is_some() {
                    return Err(FetchError::Config("ssh remotes use ssh_key, not passwords".into()));
                }
                let known_hosts = spec.ssh_known_hosts.clone().unwrap_or_else(|| staging.join(".ssh_known_hosts"));
                let mut ssh = vec![
                    "ssh".to_string(),
                    "-o".into(),
                    "BatchMode=yes".into(),
                    "-o".into(),
                    "StrictHostKeyChecking=accept-new".into(),
                    "-o".into(),
                    format!("UserKnownHostsFile={}", known_hosts.display()),
                ];
                if let Some(p) = url.port() {
                    ssh.extend(["-p".into(), p.to_string()]);
                }
                if let Some(k) = &spec.ssh_key {
                    ssh.extend(["-i".into(), k.display().to_string(), "-o".into(), "IdentitiesOnly=yes".into()]);
                }
                Ok(Self {
                    source: format!("{user_prefix}{host}:{path}"),
                    display: format!("ssh://{host}{path}"),
                    daemon: false,
                    staging,
                    password: None,
                    ssh_command: Some(ssh.join(" ")),
                    opts,
                })
            }
            s => Err(FetchError::Config(format!("not an rsync URL scheme: {s}"))),
        }
    }

    pub fn staging(&self) -> &Path {
        &self.staging
    }

    /// Runs rsync for `paths`. Returns (exit code, stderr).
    ///
    /// With `always`, rsync transfers the files even if size and modification
    /// time match the staged copy (`--ignore-times`, still delta-compressed).
    /// Used for the small top-level metadata files, whose size often stays the
    /// same between upstream updates; bulk transfers rely on the quick check
    /// because every file is verified against the metadata checksums
    /// afterwards anyway. (`--checksum` would do too, but many public mirrors
    /// refuse it because of the server-side load.)
    async fn run(&self, paths: &[&RelPath], always: bool) -> Result<(i32, String), FetchError> {
        let mut list = String::new();
        for p in paths {
            list.push_str(p.as_str());
            list.push('\n');
        }
        let list_file = self.staging.with_extension("files-from");
        tokio::fs::write(&list_file, list).await.map_err(|e| FetchError::Store(StoreError::io(&list_file)(e)))?;
        let mut cmd = Command::new(&self.opts.rsync_binary);
        cmd.arg("--recursive")
            .arg("--times")
            // Mirrors often publish files as symlinks (e.g. Debian's InRelease
            // pointing into by-hash); we want the content.
            .arg("--copy-links")
            .arg("--no-motd")
            .arg(format!("--files-from={}", list_file.display()))
            .arg("--partial-dir=.rsync-partial")
            .arg(format!("--timeout={}", self.opts.timeout.as_secs().max(1)))
            .arg("--out-format=%n");
        if always {
            cmd.arg("--ignore-times");
        }
        if self.daemon {
            cmd.arg("--contimeout=60");
        }
        if let Some(bw) = self.opts.bandwidth_limit {
            cmd.arg(format!("--bwlimit={}", (bw / 1024).max(1)));
        }
        if let Some(ssh) = &self.ssh_command {
            cmd.arg("-e").arg(ssh);
        }
        cmd.arg(&self.source).arg(format!("{}/", self.staging.display()));
        if let Some(p) = &self.password {
            cmd.env("RSYNC_PASSWORD", p);
        } else {
            cmd.env_remove("RSYNC_PASSWORD");
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        debug!(source = %self.display, files = paths.len(), "running rsync");
        let out = cmd
            .output()
            .await
            .map_err(|e| FetchError::Config(format!("cannot run {}: {e}", self.opts.rsync_binary.display())))?;
        let _ = tokio::fs::remove_file(&list_file).await;
        let transferred = out.stdout.iter().filter(|b| **b == b'\n').count();
        debug!(transferred, "rsync finished");
        Ok((out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).into_owned()))
    }

    /// Maps rsync error lines to the requested paths they mention.
    fn missing_from_stderr(stderr: &str, paths: &[&RelPath]) -> HashMap<RelPath, Missing> {
        let mut out = HashMap::new();
        for line in stderr.lines() {
            let lower = line.to_ascii_lowercase();
            let kind = if lower.contains("no such file") {
                "not found"
            } else if lower.contains("permission denied") {
                "permission denied"
            } else if lower.contains("vanished") {
                "vanished upstream"
            } else {
                continue;
            };
            let Some(start) = line.find('"') else { continue };
            let Some(len) = line[start + 1..].find('"') else { continue };
            let quoted = &line[start + 1..start + 1 + len];
            for p in paths {
                if quoted == p.as_str() || quoted.ends_with(&format!("/{}", p.as_str())) {
                    out.insert((*p).clone(), Missing::Inaccessible(kind.to_string()));
                }
            }
        }
        out
    }

    fn fatal_error(stderr: &str) -> Option<FetchError> {
        let s = stderr.to_ascii_lowercase();
        if s.contains("auth failed") || s.contains("permission denied (publickey") {
            return Some(FetchError::Auth(first_error_line(stderr)));
        }
        if s.contains("unknown module") || s.contains("host key verification failed") {
            return Some(FetchError::Config(first_error_line(stderr)));
        }
        None
    }
}

fn first_error_line(stderr: &str) -> String {
    stderr
        .lines()
        .find(|l| l.contains("ERROR") || l.contains("rsync:") || l.contains("denied"))
        .unwrap_or(stderr.lines().next().unwrap_or("rsync failed"))
        .trim()
        .to_string()
}

/// Entry point for the fuzzer: parses rsync's error output.
#[doc(hidden)]
pub fn fuzz_stderr(stderr: &str, paths: &[RelPath]) -> usize {
    let refs: Vec<&RelPath> = paths.iter().collect();
    RsyncTransport::missing_from_stderr(stderr, &refs).len()
        + usize::from(RsyncTransport::fatal_error(stderr).is_some())
}

impl RsyncTransport {
    /// Whether rsync left a regular file at `local`. Links are refused, also
    /// in parent directories: `--copy-links` never creates them, so one here
    /// was planted, and following it could publish a file of this machine.
    fn staged(&self, local: &Path) -> Result<bool, FetchError> {
        let meta = match std::fs::symlink_metadata(local) {
            Ok(m) => m,
            Err(_) => return Ok(false),
        };
        let inside = match (std::fs::canonicalize(local), std::fs::canonicalize(&self.staging)) {
            (Ok(f), Ok(root)) => f.starts_with(&root),
            _ => false,
        };
        if meta.file_type().is_symlink() || !inside {
            return Err(FetchError::Config(format!(
                "{} in the rsync staging directory is a symbolic link or leads outside it; refusing to use it",
                local.display()
            )));
        }
        Ok(meta.is_file())
    }
}

#[async_trait]
impl Transport for RsyncTransport {
    fn describe(&self) -> String {
        self.display.clone()
    }

    async fn fetch(&self, req: &FileReq, store: &dyn BlobStore, progress: &Progress) -> FetchResult {
        // Small single-file transfers (top-level metadata).
        let paths = [&req.path];
        let mut last = String::new();
        for attempt in 0..=self.opts.retries {
            let (code, stderr) = self.run(&paths, true).await?;
            if let Some(e) = Self::fatal_error(&stderr) {
                return Err(e);
            }
            let local = req.path.under(&self.staging);
            if self.staged(&local)? {
                return match store.ingest_file(&local, &req.expect, IngestMode::Hardlink).await {
                    Ok(info) => {
                        progress.add_bytes(info.size);
                        Ok(Outcome::Stored(info))
                    }
                    Err(e) if e.is_verification() => {
                        let _ = tokio::fs::remove_file(&local).await;
                        Err(FetchError::Verification { path: req.path.to_string(), source: e })
                    }
                    Err(e) => Err(e.into()),
                };
            }
            if let Some(Missing::Inaccessible(reason)) = Self::missing_from_stderr(&stderr, &paths).remove(&req.path) {
                return Ok(Outcome::Inaccessible { status: None, reason });
            }
            last = format!("rsync exit code {code}: {}", first_error_line(&stderr));
            if attempt < self.opts.retries {
                progress.retries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tokio::time::sleep(backoff(self.opts.backoff, attempt)).await;
            }
        }
        Err(FetchError::Transient { path: req.path.to_string(), message: last })
    }

    async fn fetch_many(
        &self,
        reqs: Vec<FileReq>,
        store: Arc<dyn BlobStore>,
        progress: Arc<Progress>,
    ) -> Vec<(FileReq, FetchResult)> {
        let mut done: Vec<(FileReq, FetchResult)> = Vec::with_capacity(reqs.len());
        let mut remaining = reqs;
        let mut errors: HashMap<RelPath, FetchError> = HashMap::new();
        for attempt in 0..=self.opts.retries {
            if remaining.is_empty() {
                break;
            }
            let paths: Vec<&RelPath> = remaining.iter().map(|r| &r.path).collect();
            let (code, stderr) = match self.run(&paths, false).await {
                Ok(r) => r,
                Err(e) => {
                    let msg = e.to_string();
                    done.extend(remaining.drain(..).map(|r| {
                        let e = FetchError::Config(msg.clone());
                        (r, Err(e))
                    }));
                    break;
                }
            };
            if let Some(e) = Self::fatal_error(&stderr) {
                let msg = e.to_string();
                warn!("{msg}");
                done.extend(remaining.drain(..).map(|r| (r, Err(FetchError::Auth(msg.clone())))));
                break;
            }
            let missing = Self::missing_from_stderr(&stderr, &paths);
            let mut retry = Vec::new();
            for r in remaining.drain(..) {
                let local = r.path.under(&self.staging);
                let staged = match self.staged(&local) {
                    Ok(s) => s,
                    Err(e) => {
                        done.push((r, Err(e)));
                        continue;
                    }
                };
                if staged {
                    match store.ingest_file(&local, &r.expect, IngestMode::Hardlink).await {
                        Ok(info) => {
                            progress.add_bytes(info.size);
                            progress.files_done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            done.push((r, Ok(Outcome::Stored(info))));
                        }
                        Err(e) if e.is_verification() => {
                            // Upstream may be mid-update: remove and transfer again.
                            let _ = tokio::fs::remove_file(&local).await;
                            errors.insert(
                                r.path.clone(),
                                FetchError::Verification { path: r.path.to_string(), source: e },
                            );
                            retry.push(r);
                        }
                        Err(e) => done.push((r, Err(e.into()))),
                    }
                } else if let Some(Missing::Inaccessible(reason)) = missing.get(&r.path) {
                    progress.files_done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    done.push((r, Ok(Outcome::Inaccessible { status: None, reason: reason.clone() })));
                } else {
                    errors.insert(
                        r.path.clone(),
                        FetchError::Transient {
                            path: r.path.to_string(),
                            message: format!("rsync exit code {code}: {}", first_error_line(&stderr)),
                        },
                    );
                    retry.push(r);
                }
            }
            remaining = retry;
            if !remaining.is_empty() && attempt < self.opts.retries {
                info!(files = remaining.len(), attempt, "retrying rsync transfer");
                progress.retries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tokio::time::sleep(backoff(self.opts.backoff, attempt)).await;
            }
        }
        for r in remaining {
            progress.files_failed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let e = errors
                .remove(&r.path)
                .unwrap_or(FetchError::Transient { path: r.path.to_string(), message: "not transferred".into() });
            done.push((r, Err(e)));
        }
        done
    }

    /// Removes staging files that are no longer part of the repository.
    async fn cleanup(&self, keep: &HashSet<RelPath>) -> Result<(), FetchError> {
        let root = self.staging.clone();
        let keep = keep.clone();
        tokio::task::spawn_blocking(move || {
            let mut removed = 0u64;
            fn walk(dir: &Path, root: &Path, keep: &HashSet<RelPath>, removed: &mut u64) -> std::io::Result<bool> {
                let mut empty = true;
                for e in std::fs::read_dir(dir)? {
                    let e = e?;
                    let path = e.path();
                    let name = e.file_name();
                    if dir == root && name.to_string_lossy().starts_with('.') {
                        empty = false; // known_hosts, partial dir
                        continue;
                    }
                    let ft = e.file_type()?;
                    if ft.is_dir() {
                        if walk(&path, root, keep, removed)? {
                            std::fs::remove_dir(&path)?;
                        } else {
                            empty = false;
                        }
                        continue;
                    }
                    let rel = path.strip_prefix(root).ok().and_then(|p| p.to_str()).and_then(|p| RelPath::new(p).ok());
                    if rel.is_some_and(|r| keep.contains(&r)) {
                        empty = false;
                    } else {
                        std::fs::remove_file(&path)?;
                        *removed += 1;
                    }
                }
                Ok(empty)
            }
            walk(&root, &root, &keep, &mut removed).map(|_| removed)
        })
        .await
        .map_err(|e| FetchError::Config(e.to_string()))?
        .map(|removed| debug!(removed, "staging cleaned"))
        .map_err(|e| FetchError::Store(StoreError::Io { path: self.staging.clone(), source: e }))
    }
}

#[cfg(test)]
mod tests {
    use rr_core::{Checksum, ChecksumAlgo};
    use rr_store::{Expect, LocalStore};
    use rr_testkit::rsync::RsyncDaemon;

    use super::*;

    fn opts() -> TransportOptions {
        let spec: RemoteSpec = toml::from_str("name = \"r\"\ntype = \"rpm\"\nurl = \"rsync://x/m/\"\n").unwrap();
        let mut o = TransportOptions::from_spec(&spec, &Default::default());
        o.backoff = std::time::Duration::from_millis(10);
        o.retries = 2;
        o
    }

    fn req(root: &Path, name: &str) -> FileReq {
        let data = std::fs::read(root.join(name)).unwrap();
        FileReq::new(
            RelPath::new(name).unwrap(),
            Expect::new(Some(data.len() as u64), Some(Checksum::of(ChecksumAlgo::Sha256, &data))),
        )
    }

    /// Links in staging (planted, rsync with --copy-links makes none) are
    /// never followed.
    #[test]
    fn staged_files_must_be_regular_and_inside() {
        let d = tempfile::tempdir().unwrap();
        let spec: RemoteSpec = toml::from_str("name = \"r\"\ntype = \"rpm\"\nurl = \"rsync://x/m/\"\n").unwrap();
        let staging = d.path().join("staging");
        let t = RsyncTransport::new(&spec, opts(), Credentials::None, staging.clone()).unwrap();
        std::fs::create_dir_all(staging.join("repodata")).unwrap();
        std::fs::write(staging.join("repodata/repomd.xml"), "x").unwrap();
        let secret = d.path().join("master.key");
        std::fs::write(&secret, "secret").unwrap();
        assert!(t.staged(&staging.join("repodata/repomd.xml")).unwrap());
        assert!(!t.staged(&staging.join("repodata/missing.xml")).unwrap());
        assert!(!t.staged(&staging.join("repodata")).unwrap(), "a directory is not a file");
        std::os::unix::fs::symlink(&secret, staging.join("repodata/repomd.xml.asc")).unwrap();
        assert!(t.staged(&staging.join("repodata/repomd.xml.asc")).is_err());
        std::os::unix::fs::symlink(d.path(), staging.join("Packages")).unwrap();
        assert!(t.staged(&staging.join("Packages/master.key")).is_err(), "link in a parent directory");
    }

    #[tokio::test]
    async fn rsync_with_auth_missing_and_denied() {
        if !rr_testkit::have_program("rsync") {
            return;
        }
        let up = tempfile::tempdir().unwrap();
        rr_testkit::copy_dir(&rr_testkit::fixture("rpm/v1"), up.path()).unwrap();
        // The daemon (same user) cannot read this file: "Permission denied".
        let secret = up.path().join("Packages/secret-tool-3.0-1.x86_64.rpm");
        let secret_req = req(up.path(), "Packages/secret-tool-3.0-1.x86_64.rpm");
        std::fs::set_permissions(&secret, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();

        let daemon = RsyncDaemon::start(up.path(), Some(("acme", "pw"))).unwrap();
        let spec: RemoteSpec =
            toml::from_str(&format!("name = \"r\"\ntype = \"rpm\"\nurl = \"{}\"\n", daemon.url())).unwrap();
        let d = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalStore::new(&d.path().join("pool"), &d.path().join("tmp")).unwrap());
        let creds = Credentials::Basic { username: "acme".into(), password: "pw".into() };
        let t = RsyncTransport::new(&spec, opts(), creds, d.path().join("staging/r")).unwrap();

        let mut reqs = vec![
            req(up.path(), "repodata/repomd.xml"),
            req(up.path(), "Packages/hello-1.0-1.noarch.rpm"),
            req(up.path(), "Packages/world-2.0-1.noarch.rpm"),
            secret_req,
        ];
        reqs.push(FileReq::new(RelPath::new("Packages/gone-1.0-1.noarch.rpm").unwrap(), Expect::none()));
        let progress = Arc::new(Progress::default());
        let res = t.fetch_many(reqs, store.clone(), progress.clone()).await;
        let by: HashMap<String, &FetchResult> = res.iter().map(|(r, o)| (r.path.to_string(), o)).collect();
        assert!(matches!(by["repodata/repomd.xml"], Ok(Outcome::Stored(_))));
        assert!(matches!(by["Packages/world-2.0-1.noarch.rpm"], Ok(Outcome::Stored(_))));
        assert!(
            matches!(by["Packages/secret-tool-3.0-1.x86_64.rpm"], Ok(Outcome::Inaccessible { reason, .. }) if reason == "permission denied"),
            "{:?}",
            by["Packages/secret-tool-3.0-1.x86_64.rpm"]
        );
        assert!(
            matches!(by["Packages/gone-1.0-1.noarch.rpm"], Ok(Outcome::Inaccessible { reason, .. }) if reason == "not found")
        );

        // Staging files share the inode with pool blobs (no copy).
        {
            use std::os::unix::fs::MetadataExt;
            let Ok(Outcome::Stored(info)) = by["Packages/world-2.0-1.noarch.rpm"] else { panic!() };
            let a = std::fs::metadata(t.staging().join("Packages/world-2.0-1.noarch.rpm")).unwrap();
            let b = std::fs::metadata(store.blob_path(&info.sha256)).unwrap();
            assert_eq!(a.ino(), b.ino());
        }

        // Cleanup removes what is no longer needed.
        let keep: HashSet<RelPath> = [RelPath::new("repodata/repomd.xml").unwrap()].into();
        t.cleanup(&keep).await.unwrap();
        assert!(t.staging().join("repodata/repomd.xml").exists());
        assert!(!t.staging().join("Packages").exists());

        // Wrong password: authentication error, no retries.
        let bad = RsyncTransport::new(
            &spec,
            opts(),
            Credentials::Basic { username: "acme".into(), password: "nope".into() },
            d.path().join("staging/bad"),
        )
        .unwrap();
        let r =
            bad.fetch(&req(up.path(), "repodata/repomd.xml"), store.as_ref(), &Progress::default()).await.unwrap_err();
        assert!(matches!(r, FetchError::Auth(_)), "{r}");
        std::fs::set_permissions(&secret, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
    }
}
