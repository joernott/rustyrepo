//! APT repositories: `mirror` (+ `resign`), `prune`, and `rebuild` from
//! uploaded packages. Layout as on Debian mirrors: `dists/<suite>/…`,
//! `by-hash/`, `pool/`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use rr_core::model::{RemoteSpec, RepositorySpec};
use rr_core::{Checksum, ChecksumAlgo, RelPath};
use rr_db::{RepositoryRow, SnapshotEntry};
use rr_deb::deb822::{self, Paragraph};
use rr_deb::packages::{BinaryEntry, SourceEntry};
use rr_deb::release::{FileSums, Release, release_date};
use rr_fetch::{FileReq, Transport};
use rr_pgp::Keyring;
use rr_rpm::compress::{Compression, compress, limited_decoder, output_limit};
use rr_store::{BlobInfo, BlobStore, Expect};
use tracing::{info, warn};

use crate::fetch::{FetchSet, fetch_optional, fetch_set, read_blob};
use crate::report::SyncReport;
use crate::rpm::{entry, fail_on, finish_snapshot};
use crate::rpm_prune::{RemoteSource, fetch_with_safeguards, settings_token, skips_due};
use crate::{Context, Result, SyncError};

/// Where the publication's public key is placed.
pub const KEY_FILE: &str = "archive-key.asc";

/// Compressed variants of an index, best first.
const VARIANTS: [(&str, Compression); 5] = [
    (".xz", Compression::Xz),
    (".gz", Compression::Gz),
    (".zst", Compression::Zstd),
    (".bz2", Compression::Bz2),
    ("", Compression::None),
];

fn rp(p: &str) -> Result<RelPath> {
    RelPath::new(p).map_err(|e| SyncError::Upstream(e.to_string()))
}

/// Verified top-level metadata of one suite.
pub struct SuiteMeta {
    pub suite: String,
    pub text: String,
    pub release: Release,
    pub inrelease: Option<BlobInfo>,
    pub release_file: Option<BlobInfo>,
    pub release_gpg: Option<BlobInfo>,
}

impl SuiteMeta {
    fn dist(&self, p: &str) -> String {
        format!("dists/{}/{p}", self.suite)
    }
}

pub struct DebUpstream {
    pub suites: Vec<SuiteMeta>,
    pub token: String,
    pub signature: Option<String>,
}

pub async fn fetch_upstream(ctx: &Context, transport: &Arc<dyn Transport>, remote: &RemoteSpec) -> Result<DebUpstream> {
    let keyring = if remote.gpg_keys.is_empty() { None } else { Some(Keyring::from_files(&remote.gpg_keys)?) };
    let mut suites = Vec::new();
    let mut token = String::new();
    let mut signature = None;
    for suite in &remote.suites {
        let d = |f: &str| rp(&format!("dists/{suite}/{f}"));
        let inrelease = fetch_optional(ctx, transport, FileReq::new(d("InRelease")?, Expect::none())).await?;
        let release_file = fetch_optional(ctx, transport, FileReq::new(d("Release")?, Expect::none())).await?;
        let release_gpg = fetch_optional(ctx, transport, FileReq::new(d("Release.gpg")?, Expect::none())).await?;
        let mut text = match (&inrelease, &release_file) {
            (Some(ir), _) => {
                let raw = String::from_utf8(read_blob(ctx.store.as_ref(), ir).await?)
                    .map_err(|_| SyncError::Upstream(format!("{suite}: InRelease is not UTF-8")))?;
                match &keyring {
                    Some(k) => {
                        let (t, v) = rr_pgp::sign::verify_clearsigned(k, &raw)
                            .map_err(|e| SyncError::Upstream(format!("{suite}: InRelease signature: {e}")))?;
                        signature = Some(v.signer_fingerprint);
                        t
                    }
                    None => {
                        rr_deb::release::cleartext(&raw).map_err(|e| SyncError::Upstream(format!("{suite}: {e}")))?
                    }
                }
            }
            (None, Some(rf)) => {
                let raw = read_blob(ctx.store.as_ref(), rf).await?;
                if let Some(k) = &keyring {
                    let gpg = release_gpg.as_ref().ok_or_else(|| {
                        SyncError::Upstream(format!("{suite}: Release is not signed, but gpg_keys are configured"))
                    })?;
                    let v = k
                        .verify_detached(&raw, &read_blob(ctx.store.as_ref(), gpg).await?)
                        .map_err(|e| SyncError::Upstream(format!("{suite}: Release.gpg: {e}")))?;
                    signature = Some(v.signer_fingerprint);
                }
                String::from_utf8(raw).map_err(|_| SyncError::Upstream(format!("{suite}: Release is not UTF-8")))?
            }
            (None, None) => return Err(SyncError::Upstream(format!("suite {suite}: no InRelease or Release file"))),
        };
        // The signed text of InRelease lacks the final newline of the Release file.
        if !text.ends_with('\n') {
            text.push('\n');
        }
        if keyring.is_some() {
            info!(suite, "Release signature verified");
        }
        let release = Release::parse(&text).map_err(|e| SyncError::Upstream(format!("{suite}: {e}")))?;
        for b in [&inrelease, &release_file, &release_gpg] {
            token.push_str(b.as_ref().map(|b| &b.sha256[..16]).unwrap_or("-"));
        }
        suites.push(SuiteMeta { suite: suite.clone(), text, release, inrelease, release_file, release_gpg });
    }
    Ok(DebUpstream { suites, token, signature })
}

/// The architecture an index file is specific to, if any.
fn arch_of(path: &str) -> Option<&str> {
    for seg in path.split('/') {
        for prefix in ["binary-", "Contents-udeb-", "Contents-", "Components-", "Commands-", "CID-Index-", "installer-"]
        {
            if let Some(rest) = seg.strip_prefix(prefix) {
                return Some(rest.split('.').next().unwrap_or(rest));
            }
        }
    }
    None
}

pub struct Selection {
    pub components: Vec<String>,
    pub architectures: Vec<String>,
    /// Strategy prune: indices that list the contents of every upstream
    /// package (Contents, dep11/AppStream, cnf/Commands) are left out; they
    /// would describe packages the repository does not have.
    pub pruned: bool,
}

fn selection(remote: &RemoteSpec, r: &Release, pruned: bool) -> Selection {
    let components = if remote.components.is_empty() { r.list("Components") } else { remote.components.clone() };
    let architectures = if remote.architectures.is_empty() {
        r.list("Architectures").into_iter().filter(|a| a != "source").collect()
    } else {
        remote.architectures.clone()
    };
    Selection { components, architectures, pruned }
}

/// Whether an index file listed in Release is mirrored.
fn wanted_index(path: &str, sel: &Selection, sources: bool) -> bool {
    let Some(comp) = sel.components.iter().filter(|c| path.starts_with(&format!("{c}/"))).max_by_key(|c| c.len())
    else {
        // Top-level files (older layouts): Contents only.
        return !sel.pruned
            && path.starts_with("Contents-")
            && arch_of(path).is_some_and(|a| sel.architectures.iter().any(|x| x == a));
    };
    let rest = &path[comp.len() + 1..];
    if rest.starts_with("debian-installer/") || rest.contains("udeb") {
        return false;
    }
    if sel.pruned && (rest.starts_with("Contents-") || rest.starts_with("dep11/") || rest.starts_with("cnf/")) {
        return false;
    }
    if rest.starts_with("source/") || rest.starts_with("Contents-source") {
        return sources;
    }
    match arch_of(rest) {
        Some(a) => a == "all" || sel.architectures.iter().any(|x| x == a),
        None => true,
    }
}

/// `comp/binary-arch/Packages` (without compression suffix) → variants found.
fn index_base(path: &str) -> (&str, Compression) {
    for (ext, c) in VARIANTS {
        if !ext.is_empty()
            && let Some(b) = path.strip_suffix(ext)
        {
            return (b, c);
        }
    }
    (path, Compression::None)
}

fn is_packages(base: &str) -> bool {
    base.ends_with("/Packages") && base.contains("/binary-")
}

fn is_sources(base: &str) -> bool {
    base.ends_with("/source/Sources")
}

/// Index files of all suites, fetched.
pub struct Indexes {
    pub set: FetchSet,
    /// suite → (path in suite → sums) of stored index files.
    pub stored: Vec<BTreeMap<String, (FileSums, BlobInfo)>>,
    pub sel: Vec<Selection>,
}

pub async fn fetch_indexes(
    ctx: &Context,
    transport: &Arc<dyn Transport>,
    remote: &RemoteSpec,
    up: &DebUpstream,
    pruned: bool,
) -> Result<Indexes> {
    // Wanted index files: (suite, base, rank of the compression, request).
    let mut wanted = Vec::new();
    let mut sels = Vec::new();
    for (i, s) in up.suites.iter().enumerate() {
        let sel = selection(remote, &s.release, pruned);
        for (p, f) in &s.release.files {
            if wanted_index(p, &sel, remote.sources) {
                let (base, c) = index_base(p);
                let rank = VARIANTS.iter().position(|(_, v)| *v == c).unwrap_or(VARIANTS.len());
                let req = FileReq::new(rp(&s.dist(p))?, Expect::new(Some(f.size), f.strongest().cloned()));
                wanted.push((i, base.to_string(), rank, req));
            }
        }
        sels.push(sel);
    }
    let set = if pruned {
        // Packages and Sources are regenerated and the rest needs only one
        // variant: fetch the best one of each index, and the others only
        // where it is missing upstream (Ubuntu lists uncompressed files it
        // does not serve).
        wanted.sort_by(|a, b| (a.0, &a.1, a.2).cmp(&(b.0, &b.1, b.2)));
        let mut groups: Vec<Vec<FileReq>> = Vec::new();
        let mut prev: Option<(usize, String)> = None;
        for (suite, base, _, req) in wanted {
            let key = Some((suite, base));
            if prev != key {
                groups.push(Vec::new());
                prev = key;
            }
            groups.last_mut().unwrap().push(req);
        }
        let mut set = FetchSet::default();
        let mut pending: Vec<usize> = (0..groups.len()).collect();
        for round in 0.. {
            let reqs: Vec<FileReq> = pending.iter().filter_map(|&g| groups[g].get(round).cloned()).collect();
            if reqs.is_empty() {
                break;
            }
            set.merge(fetch_set(ctx, transport, reqs, "index files").await?);
            pending.retain(|&g| !groups[g].iter().take(round + 1).any(|r| set.stored.contains_key(&r.path)));
        }
        set
    } else {
        fetch_set(ctx, transport, wanted.into_iter().map(|w| w.3).collect(), "index files").await?
    };
    fail_on(&set, "index files")?;
    let mut stored = Vec::new();
    for s in &up.suites {
        let mut m = BTreeMap::new();
        let mut bases: HashMap<String, bool> = HashMap::new();
        for (p, f) in &s.release.files {
            let full = s.dist(p);
            let (base, _) = index_base(p);
            if let Some(b) = RelPath::new(&full).ok().and_then(|r| set.stored.get(&r)) {
                m.insert(p.clone(), (f.clone(), b.clone()));
                bases.insert(base.to_string(), true);
            } else {
                bases.entry(base.to_string()).or_insert(false);
            }
        }
        for (base, found) in &bases {
            if !found && (is_packages(base) || is_sources(base)) {
                let wanted = s
                    .release
                    .files
                    .keys()
                    .any(|p| index_base(p).0 == base && wanted_index(p, &sels[stored.len()], remote.sources));
                if wanted {
                    return Err(SyncError::Upstream(format!("{}: no variant of {base} is available", s.suite)));
                }
            }
        }
        stored.push(m);
    }
    Ok(Indexes { set, stored, sel: sels })
}

/// Best stored variant of each Packages/Sources index of a suite.
fn best_variants(
    stored: &BTreeMap<String, (FileSums, BlobInfo)>,
    pred: fn(&str) -> bool,
) -> Vec<(String, Compression, BlobInfo)> {
    let mut best: BTreeMap<String, (usize, Compression, BlobInfo)> = BTreeMap::new();
    for (p, (_, b)) in stored {
        let (base, c) = index_base(p);
        if !pred(base) {
            continue;
        }
        let rank = VARIANTS.iter().position(|v| v.1 == c).unwrap_or(9);
        if best.get(base).is_none_or(|e| rank < e.0) {
            best.insert(base.to_string(), (rank, c, b.clone()));
        }
    }
    best.into_iter().map(|(k, (_, c, b))| (k, c, b)).collect()
}

/// Streams the paragraphs of a pool blob.
async fn read_paragraphs<T: Send + 'static>(
    ctx: &Context,
    blob: &BlobInfo,
    comp: Compression,
    f: impl FnMut(Paragraph) -> rr_deb::Result<Option<T>> + Send + 'static,
) -> Result<Vec<T>> {
    let path = ctx.store.local_path(&blob.sha256).ok_or_else(|| SyncError::Other("no local pool".into()))?;
    let limit = output_limit(blob.size, None);
    tokio::task::spawn_blocking(move || -> Result<Vec<T>> {
        let mut f = f;
        let file = std::fs::File::open(&path).map_err(|e| SyncError::Other(format!("{}: {e}", path.display())))?;
        let r = limited_decoder(file, comp, limit).map_err(|e| SyncError::Upstream(e.to_string()))?;
        let mut out = Vec::new();
        deb822::parse(r, |p| {
            if let Some(t) = f(p)? {
                out.push(t);
            }
            Ok(())
        })
        .map_err(|e| SyncError::Upstream(e.to_string()))?;
        Ok(out)
    })
    .await
    .map_err(|e| SyncError::Other(e.to_string()))?
}

/// All binary entries per (suite index, Packages base path).
async fn binary_entries(
    ctx: &Context,
    up: &DebUpstream,
    idx: &Indexes,
) -> Result<Vec<(usize, String, Vec<BinaryEntry>)>> {
    let mut out = Vec::new();
    for (i, stored) in idx.stored.iter().enumerate() {
        for (base, comp, blob) in best_variants(stored, is_packages) {
            let entries = read_paragraphs(ctx, &blob, comp, |p| BinaryEntry::from_paragraph(&p).map(Some)).await?;
            info!(suite = %up.suites[i].suite, "{base}: {} packages", entries.len());
            out.push((i, base, entries));
        }
    }
    Ok(out)
}

async fn source_entries(ctx: &Context, idx: &Indexes) -> Result<Vec<SourceEntry>> {
    let mut out = Vec::new();
    for stored in &idx.stored {
        for (_, comp, blob) in best_variants(stored, is_sources) {
            out.extend(read_paragraphs(ctx, &blob, comp, |p| SourceEntry::from_paragraph(&p).map(Some)).await?);
        }
    }
    Ok(out)
}

fn by_hash_entries(dir_path: &str, f: &FileSums, blob: &BlobInfo, out: &mut Vec<SnapshotEntry>) {
    let dir = dir_path.rsplit_once('/').map(|d| d.0).unwrap_or("");
    for (name, algo) in [("SHA256", ChecksumAlgo::Sha256), ("SHA512", ChecksumAlgo::Sha512)] {
        if let Some(c) = f.get(algo)
            && let Ok(p) = RelPath::new(&format!("{dir}/by-hash/{name}/{}", c.value))
        {
            out.push(entry(&p, blob, "metadata"));
        }
    }
}

async fn sign_suite(ctx: &Context, key: &str, text: &str) -> Result<(BlobInfo, BlobInfo, BlobInfo, String, String)> {
    let (signer, row) = ctx.signer(key).await?;
    let t = text.to_string();
    let (inrel, gpg) = tokio::task::spawn_blocking(move || -> Result<(String, String)> {
        Ok((signer.clearsign(&t)?, signer.sign_detached(t.as_bytes())?))
    })
    .await
    .map_err(|e| SyncError::Other(e.to_string()))??;
    Ok((
        ctx.store.put_bytes(text.as_bytes(), &Expect::none()).await?,
        ctx.store.put_bytes(inrel.as_bytes(), &Expect::none()).await?,
        ctx.store.put_bytes(gpg.as_bytes(), &Expect::none()).await?,
        row.public_key,
        row.fingerprint,
    ))
}

fn unchanged(latest: &Option<rr_db::SnapshotRow>, token: &str) -> bool {
    latest.as_ref().and_then(|s| s.upstream_token.as_deref()) == Some(token)
}

fn tally(report: &mut SyncReport, sets: &[&FetchSet]) {
    for s in sets {
        report.downloaded_files += s.downloaded_files;
        report.downloaded_bytes += s.downloaded_bytes;
        report.reused_files += s.reused_files;
        report.retries += s.retries;
    }
}

#[allow(clippy::too_many_arguments)]
async fn store_snapshot(
    ctx: &Context,
    repo: &RepositoryRow,
    spec: &RepositorySpec,
    transport: Option<&Arc<dyn Transport>>,
    token: &str,
    mut entries: Vec<SnapshotEntry>,
    report: &mut SyncReport,
    job_id: Option<i64>,
    started: Instant,
) -> Result<()> {
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries.dedup_by(|a, b| a.path == b.path);
    report.changed = true;
    report.files = entries.len() as u64;
    report.total_bytes = entries.iter().map(|e| e.size as u64).sum();
    finish_snapshot(ctx, repo, spec, transport, token, entries, report, job_id, started).await
}

/// Strategy `mirror`: upstream files byte-identical (optionally re-signed).
#[allow(clippy::too_many_arguments)]
pub async fn sync_mirror(
    ctx: &Context,
    repo: &RepositoryRow,
    spec: &RepositorySpec,
    remote: &RemoteSpec,
    transport: Arc<dyn Transport>,
    force: bool,
    job_id: Option<i64>,
) -> Result<SyncReport> {
    let started = Instant::now();
    let mut report = SyncReport { repository: repo.name.clone(), ..Default::default() };
    info!(upstream = %transport.describe(), "syncing {} (APT mirror)", repo.name);
    let up = fetch_upstream(ctx, &transport, remote).await?;
    report.signature = up.signature.clone();
    let mut token = up.token.clone();
    if let Some(k) = spec.signing_key.as_deref().filter(|_| spec.resign) {
        token = format!("{token}|{}", settings_token(spec, &ctx.db.signing_key(k).await?.fingerprint));
    }
    let latest = ctx.db.latest_snapshot(repo.id).await?;
    if !force && unchanged(&latest, &token) {
        info!("upstream unchanged since snapshot #{}", latest.as_ref().unwrap().id);
        report.published = crate::publish::publish_latest(ctx, repo.id).await?;
        report.duration_secs = started.elapsed().as_secs_f64();
        return Ok(report);
    }
    let idx = fetch_indexes(ctx, &transport, remote, &up, false).await?;
    let bins = binary_entries(ctx, &up, &idx).await?;
    let mut files: BTreeMap<String, FileReq> = BTreeMap::new();
    for (_, _, es) in &bins {
        for e in es {
            files.entry(e.filename.to_string()).or_insert_with(|| {
                FileReq::new(e.filename.clone(), Expect::new(Some(e.size), Some(e.checksum.clone())))
            });
        }
    }
    report.packages = files.len() as u64;
    if remote.sources {
        for s in source_entries(ctx, &idx).await? {
            for (p, size, c) in s.files {
                files.entry(p.to_string()).or_insert_with(|| FileReq::new(p, Expect::new(Some(size), Some(c))));
            }
        }
    }
    let pkg_set = fetch_set(ctx, &transport, files.into_values().collect(), "packages").await?;
    fail_on(&pkg_set, "packages")?;
    if !pkg_set.inaccessible.is_empty() {
        let (r, status, reason) = &pkg_set.inaccessible[0];
        return Err(SyncError::Upstream(format!(
            "{} packages are not accessible, e.g. {} ({}{reason}); use strategy `prune` with on_inaccessible = \"skip\" for partial-access repositories",
            pkg_set.inaccessible.len(),
            r.path,
            status.map(|s| format!("HTTP {s} ")).unwrap_or_default(),
        )));
    }

    let mut entries = Vec::new();
    for (i, s) in up.suites.iter().enumerate() {
        let d = |f: &str| rp(&s.dist(f));
        if spec.resign {
            let key = spec.signing_key.as_deref().unwrap_or_default();
            let (rel, inrel, gpg, public, fpr) = sign_suite(ctx, key, &s.text).await?;
            info!(suite = %s.suite, key = %fpr, "re-signed Release");
            entries.push(entry(&d("Release")?, &rel, "metadata"));
            entries.push(entry(&d("InRelease")?, &inrel, "metadata"));
            entries.push(entry(&d("Release.gpg")?, &gpg, "metadata"));
            let k = ctx.store.put_bytes(public.as_bytes(), &Expect::none()).await?;
            entries.push(entry(&rp(KEY_FILE)?, &k, "metadata"));
        } else {
            for (name, b) in
                [("InRelease", &s.inrelease), ("Release", &s.release_file), ("Release.gpg", &s.release_gpg)]
            {
                if let Some(b) = b {
                    entries.push(entry(&d(name)?, b, "metadata"));
                }
            }
        }
        for (p, (f, b)) in &idx.stored[i] {
            let full = s.dist(p);
            entries.push(entry(&rp(&full)?, b, "metadata"));
            if s.release.acquire_by_hash() {
                by_hash_entries(&full, f, b, &mut entries);
            }
        }
    }
    for (p, b) in &pkg_set.stored {
        entries.push(entry(p, b, "package"));
    }
    tally(&mut report, &[&idx.set, &pkg_set]);
    store_snapshot(ctx, repo, spec, Some(&transport), &token, entries, &mut report, job_id, started).await?;
    Ok(report)
}

/// A generated index file (Packages/Sources) with its Release listing.
struct Generated {
    /// (path in suite, sums, blob or None when only listed).
    files: Vec<(String, FileSums, Option<BlobInfo>)>,
}

/// Writes `<base>` uncompressed (listed only), `.gz` and `.xz`.
async fn write_index(ctx: &Context, base: &str, text: &str) -> Result<Generated> {
    let sums = |data: &[u8]| FileSums {
        size: data.len() as u64,
        sums: vec![Checksum::of(ChecksumAlgo::Md5, data), Checksum::of(ChecksumAlgo::Sha256, data)],
    };
    let data = text.as_bytes().to_vec();
    let (gz, xz) = tokio::task::spawn_blocking(move || -> std::io::Result<(Vec<u8>, Vec<u8>)> {
        Ok((compress(&data, Compression::Gz)?, compress(&data, Compression::Xz)?))
    })
    .await
    .map_err(|e| SyncError::Other(e.to_string()))?
    .map_err(|e| SyncError::Other(e.to_string()))?;
    let mut files = vec![(base.to_string(), sums(text.as_bytes()), None)];
    for (ext, z) in [(".gz", gz), (".xz", xz)] {
        let b = ctx.store.put_bytes(&z, &Expect::none()).await?;
        files.push((format!("{base}{ext}"), sums(&z), Some(b)));
    }
    Ok(Generated { files })
}

/// Our Release for a suite: upstream header (if any) with our changes.
fn make_release(
    header: Option<&Paragraph>,
    suite: &str,
    components: &[String],
    architectures: &[String],
    origin: &str,
) -> Release {
    let mut h = header.cloned().unwrap_or_default();
    for f in ["Valid-Until", "Signed-By", "Date", "Architectures", "Components", "Acquire-By-Hash"] {
        h.remove(f);
    }
    if h.get("Origin").is_none() {
        h.set("Origin", origin);
    }
    if h.get("Label").is_none() {
        h.set("Label", origin);
    }
    if h.get("Suite").is_none() {
        h.set("Suite", suite);
    }
    if h.get("Codename").is_none() {
        h.set("Codename", suite.rsplit('/').next().unwrap_or(suite));
    }
    h.set("Date", release_date(rr_core::time::now()));
    h.set("Architectures", architectures.join(" "));
    h.set("Components", components.join(" "));
    h.set("Acquire-By-Hash", "yes");
    Release { header: h, files: BTreeMap::new() }
}

/// Signs and lists a generated suite.
async fn finish_suite(
    ctx: &Context,
    spec: &RepositorySpec,
    suite: &str,
    mut release: Release,
    served: Vec<(String, FileSums, Option<BlobInfo>)>,
    entries: &mut Vec<SnapshotEntry>,
) -> Result<()> {
    for (p, f, _) in &served {
        release.files.insert(p.clone(), f.clone());
    }
    let text = release.to_text(&[ChecksumAlgo::Md5, ChecksumAlgo::Sha256]);
    let d = |f: &str| rp(&format!("dists/{suite}/{f}"));
    match spec.signing_key.as_deref() {
        Some(key) => {
            let (rel, inrel, gpg, public, fpr) = sign_suite(ctx, key, &text).await?;
            info!(suite, key = %fpr, "signed Release");
            entries.push(entry(&d("Release")?, &rel, "metadata"));
            entries.push(entry(&d("InRelease")?, &inrel, "metadata"));
            entries.push(entry(&d("Release.gpg")?, &gpg, "metadata"));
            let k = ctx.store.put_bytes(public.as_bytes(), &Expect::none()).await?;
            entries.push(entry(&rp(KEY_FILE)?, &k, "metadata"));
        }
        None => {
            let rel = ctx.store.put_bytes(text.as_bytes(), &Expect::none()).await?;
            entries.push(entry(&d("Release")?, &rel, "metadata"));
        }
    }
    for (p, f, b) in served {
        if let Some(b) = b {
            let full = format!("dists/{suite}/{p}");
            entries.push(entry(&rp(&full)?, &b, "metadata"));
            by_hash_entries(&full, &f, &b, entries);
        }
    }
    Ok(())
}

/// Strategy `prune`: keep the packages we may (and want to) download,
/// regenerate Packages/Sources and Release, sign with our key.
pub async fn sync_prune(
    ctx: &Context,
    repo: &RepositoryRow,
    spec: &RepositorySpec,
    src: RemoteSource<'_>,
    force: bool,
    job_id: Option<i64>,
) -> Result<SyncReport> {
    let started = Instant::now();
    let mut report = SyncReport { repository: repo.name.clone(), ..Default::default() };
    let remote = src.spec;
    info!(upstream = %src.transport.describe(), "syncing {} (APT prune)", repo.name);
    let key = spec.signing_key.as_deref().ok_or_else(|| SyncError::Config("prune needs signing_key".into()))?;
    let up = fetch_upstream(ctx, &src.transport, remote).await?;
    report.signature = up.signature.clone();
    let token = format!("{}|{}", up.token, settings_token(spec, &ctx.db.signing_key(key).await?.fingerprint));
    let (_, _, any_due) = skips_due(ctx, &src).await?;
    let latest = ctx.db.latest_snapshot(repo.id).await?;
    if !force && unchanged(&latest, &token) && !any_due {
        info!("upstream unchanged since snapshot #{}", latest.as_ref().unwrap().id);
        report.published = crate::publish::publish_latest(ctx, repo.id).await?;
        report.duration_secs = started.elapsed().as_secs_f64();
        return Ok(report);
    }
    let idx = fetch_indexes(ctx, &src.transport, remote, &up, true).await?;
    let bins = binary_entries(ctx, &up, &idx).await?;

    // Filters apply per name/arch across all indexes.
    let mut all: BTreeMap<String, BinaryEntry> = BTreeMap::new();
    for (_, _, es) in &bins {
        for e in es {
            all.entry(e.filename.to_string()).or_insert_with(|| e.clone());
        }
    }
    let listed: HashSet<String> = all.keys().cloned().collect();
    let wanted = crate::filters::apply(all.into_values().collect(), &spec.filters);
    info!("upstream lists {} packages, {} pass the filters", listed.len(), wanted.len());
    let reqs = wanted
        .iter()
        .map(|e| FileReq::new(e.filename.clone(), Expect::new(Some(e.size), Some(e.checksum.clone()))))
        .collect();
    let pkg_set = fetch_with_safeguards(ctx, &src, reqs, &listed, &mut report).await?;
    let kept: Arc<HashSet<String>> = Arc::new(pkg_set.stored.keys().map(|p| p.to_string()).collect());
    let kept_sources: HashSet<String> = wanted
        .iter()
        .filter(|e| kept.contains(e.filename.as_str()))
        .map(|e| e.source.clone().unwrap_or(e.name.clone()))
        .collect();
    report.packages = kept.len() as u64;

    let mut entries = Vec::new();
    let mut src_set = FetchSet::default();
    for (i, s) in up.suites.iter().enumerate() {
        let sel = &idx.sel[i];
        let mut served: Vec<(String, FileSums, Option<BlobInfo>)> = Vec::new();
        let mut regenerated: BTreeSet<String> = BTreeSet::new();
        // Packages: filter the stanzas of the best variant.
        for (base, comp, blob) in best_variants(&idx.stored[i], is_packages) {
            let k = kept.clone();
            let stanzas = read_paragraphs(ctx, &blob, comp, move |p| {
                Ok(p.get("Filename").filter(|f| k.contains(*f)).map(|_| p.to_text()))
            })
            .await?;
            served.extend(write_index(ctx, &base, &stanzas.join("\n")).await?.files);
            regenerated.insert(base);
        }
        // Sources: keep the source packages of kept binaries.
        if remote.sources {
            for (base, comp, blob) in best_variants(&idx.stored[i], is_sources) {
                let names: HashSet<String> = kept_sources.clone();
                let stanzas = read_paragraphs(ctx, &blob, comp, move |p| {
                    Ok(p.get("Package")
                        .filter(|n| names.contains(*n))
                        .map(|_| (p.to_text(), SourceEntry::from_paragraph(&p))))
                })
                .await?;
                let mut reqs = Vec::new();
                let mut texts = Vec::new();
                for (t, e) in stanzas {
                    for (p, size, c) in e.map_err(|e| SyncError::Upstream(e.to_string()))?.files {
                        reqs.push(FileReq::new(p, Expect::new(Some(size), Some(c))));
                    }
                    texts.push(t);
                }
                let set = fetch_set(ctx, &src.transport, reqs, "source files").await?;
                fail_on(&set, "source files")?;
                for (p, b) in &set.stored {
                    entries.push(entry(p, b, "package"));
                }
                src_set.downloaded_files += set.downloaded_files;
                src_set.downloaded_bytes += set.downloaded_bytes;
                served.extend(write_index(ctx, &base, &texts.join("\n")).await?.files);
                regenerated.insert(base);
            }
        }
        // Everything else (i18n, per-arch Release) passes through.
        for (p, (f, b)) in &idx.stored[i] {
            if !regenerated.contains(index_base(p).0) {
                served.push((p.clone(), f.clone(), Some(b.clone())));
            }
        }
        let mut archs: Vec<String> = s
            .release
            .list("Architectures")
            .into_iter()
            .filter(|a| sel.architectures.contains(a) || a == "all")
            .collect();
        if archs.is_empty() {
            archs = sel.architectures.clone();
        }
        let release = make_release(Some(&s.release.header), &s.suite, &sel.components, &archs, &repo.name);
        finish_suite(ctx, spec, &s.suite, release, served, &mut entries).await?;
    }
    for (p, b) in &pkg_set.stored {
        entries.push(entry(p, b, "package"));
    }
    tally(&mut report, &[&idx.set, &pkg_set, &src_set]);
    store_snapshot(ctx, repo, spec, Some(&src.transport), &token, entries, &mut report, job_id, started).await?;
    Ok(report)
}

/// Cached control data of an uploaded `.deb`.
#[derive(serde::Serialize, serde::Deserialize)]
struct DebMeta {
    control: String,
    size: u64,
    md5: String,
    sha1: String,
    sha512: String,
}

async fn deb_meta(ctx: &Context, sha256: &str) -> Result<DebMeta> {
    if let Some(z) = ctx.db.package_meta(sha256).await?
        && let Ok(json) = rr_rpm::compress::decompress(&z, Compression::Zstd)
        && let Ok(m) = serde_json::from_slice::<DebMeta>(&json)
    {
        return Ok(m);
    }
    let path = ctx.store.local_path(sha256).ok_or_else(|| SyncError::Other("no local pool".into()))?;
    let (m, z) = tokio::task::spawn_blocking(move || -> Result<(DebMeta, Vec<u8>)> {
        let control = rr_deb::debfile::read_control_file(&path).map_err(|e| SyncError::Upstream(e.to_string()))?;
        let sums = rr_deb::debfile::hash_file(&path).map_err(|e| SyncError::Other(e.to_string()))?;
        let m = DebMeta {
            control: control.to_text(),
            size: sums.size,
            md5: sums.md5.value,
            sha1: sums.sha1.value,
            sha512: sums.sha512.value,
        };
        let json = serde_json::to_vec(&m).map_err(|e| SyncError::Other(e.to_string()))?;
        let z = compress(&json, Compression::Zstd).map_err(|e| SyncError::Other(e.to_string()))?;
        Ok((m, z))
    })
    .await
    .map_err(|e| SyncError::Other(e.to_string()))??;
    ctx.db.put_package_meta(sha256, "deb", &z).await?;
    Ok(m)
}

/// Strategy `rebuild` from uploaded packages.
pub async fn sync_rebuild(
    ctx: &Context,
    repo: &RepositoryRow,
    spec: &RepositorySpec,
    job_id: Option<i64>,
) -> Result<SyncReport> {
    let started = Instant::now();
    let mut report = SyncReport { repository: repo.name.clone(), ..Default::default() };
    let apt = spec.apt.clone().unwrap_or_default();
    let uploads = ctx.db.uploads(repo.id).await?;
    info!("rebuilding {} from {} uploaded packages", repo.name, uploads.len());
    let mut archs: BTreeSet<String> = if apt.architectures.is_empty() {
        ["amd64".to_string()].into()
    } else {
        apt.architectures.iter().cloned().collect()
    };
    let mut stanzas: Vec<(String, Paragraph)> = Vec::new();
    for u in &uploads {
        let m = deb_meta(ctx, &u.sha256).await?;
        let control = deb822::parse_all(m.control.as_bytes()).map_err(|e| SyncError::Other(e.to_string()))?.remove(0);
        let sums = rr_deb::debfile::DebSums {
            size: m.size,
            md5: Checksum::new(ChecksumAlgo::Md5, &m.md5).map_err(|e| SyncError::Other(e.to_string()))?,
            sha1: Checksum::new(ChecksumAlgo::Sha1, &m.sha1).map_err(|e| SyncError::Other(e.to_string()))?,
            sha256: Checksum::sha256(&u.sha256).map_err(|e| SyncError::Other(e.to_string()))?,
            sha512: Checksum::new(ChecksumAlgo::Sha512, &m.sha512).map_err(|e| SyncError::Other(e.to_string()))?,
        };
        let arch = control.get("Architecture").unwrap_or("all").to_string();
        if arch != "all" {
            archs.insert(arch.clone());
        }
        stanzas.push((arch, rr_deb::debfile::package_stanza(&control, &u.path, &sums)));
    }
    let comp = apt.component().to_string();
    let mut served = Vec::new();
    for a in &archs {
        let text: Vec<String> =
            stanzas.iter().filter(|(arch, _)| arch == a || arch == "all").map(|(_, p)| p.to_text()).collect();
        served.extend(write_index(ctx, &format!("{comp}/binary-{a}/Packages"), &text.join("\n")).await?.files);
    }
    let archs: Vec<String> = archs.into_iter().collect();
    let mut release = make_release(
        None,
        apt.suite(),
        std::slice::from_ref(&comp),
        &archs,
        apt.origin.as_deref().unwrap_or(&repo.name),
    );
    if let Some(l) = &apt.label {
        release.header.set("Label", l.clone());
    }
    let mut entries = Vec::new();
    finish_suite(ctx, spec, apt.suite(), release, served, &mut entries).await?;
    for u in &uploads {
        let info = BlobInfo { sha256: u.sha256.clone(), size: u.size as u64, existed: true, checksums: vec![] };
        entries.push(entry(&rp(&u.path)?, &info, "package"));
    }
    report.packages = uploads.len() as u64;
    let token = format!("deb-rebuild|{}", crate::rpm_rebuild::upload_token(&uploads));
    store_snapshot(ctx, repo, spec, None, &token, entries, &mut report, job_id, started).await?;
    if uploads.is_empty() {
        warn!("{} has no packages", repo.name);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_selection() {
        let mut sel = Selection {
            components: vec!["main".into(), "contrib".into()],
            architectures: vec!["amd64".into()],
            pruned: false,
        };
        for (p, want) in [
            ("main/binary-amd64/Packages.xz", true),
            ("main/binary-arm64/Packages.xz", false),
            ("main/binary-all/Packages.xz", true),
            ("main/i18n/Translation-en.bz2", true),
            ("main/Contents-amd64.gz", true),
            ("main/Contents-arm64.gz", false),
            ("main/Contents-udeb-amd64.gz", false),
            ("main/debian-installer/binary-amd64/Packages.xz", false),
            ("main/source/Sources.xz", false),
            ("main/dep11/Components-amd64.yml.gz", true),
            ("main/dep11/Components-arm64.yml.gz", false),
            ("main/dep11/icons-64x64.tar.gz", true),
            ("non-free/binary-amd64/Packages.xz", false),
            ("main/cnf/Commands-amd64.xz", true),
        ] {
            assert_eq!(wanted_index(p, &sel, false), want, "{p}");
        }
        assert!(wanted_index("main/source/Sources.xz", &sel, true));
        sel.pruned = true;
        for (p, want) in [
            ("main/binary-amd64/Packages.xz", true),
            ("main/i18n/Translation-en.bz2", true),
            ("main/binary-amd64/Release", true),
            ("main/Contents-amd64.gz", false),
            ("Contents-amd64.gz", false),
            ("main/dep11/Components-amd64.yml.gz", false),
            ("main/dep11/icons-64x64.tar.gz", false),
            ("main/cnf/Commands-amd64.xz", false),
        ] {
            assert_eq!(wanted_index(p, &sel, false), want, "{p}");
        }
        assert_eq!(index_base("main/binary-amd64/Packages.xz"), ("main/binary-amd64/Packages", Compression::Xz));
    }
}
