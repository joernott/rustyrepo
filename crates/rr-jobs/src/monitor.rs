//! Release monitors (`rr_core::monitor`): finding the newest version
//! upstream, comparing it with the package in the local repository, and the
//! actions for a new version.
//!
//! Checks run in the scheduler's task (they are a few HTTP requests), not as
//! jobs; what they find is stored with the monitor. The download action
//! queues an upload job, so the packages go through the same checks as
//! packages uploaded by hand.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use futures_util::StreamExt;
use rr_core::model::Secret;
use rr_core::monitor::{DEFAULT_TAG_PATTERN, MonitorAction, MonitorSpec, SourceKind, expand, project_path};
use rr_db::{CheckResult, MonitorRow};
use rr_sync::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tracing::{info, warn};

use crate::runner::{JobRunner, JobSpec};

/// Largest page a `regex` source reads.
const MAX_PAGE: usize = 4 << 20;
/// Largest API answer.
const MAX_JSON: usize = 16 << 20;
/// Largest package a download action fetches.
const MAX_PACKAGE: u64 = 4 << 30;

/// A release asset (or downloadable file) of the newest version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub url: String,
}

/// The newest version upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub version: String,
    pub tag: String,
    pub assets: Vec<Asset>,
}

/// What the UI and the API show about a monitor.
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    /// Newest version of the package in the repository's latest snapshot.
    pub current: Option<String>,
    /// The newest version upstream is newer than `current` and was neither
    /// handled (action run) nor acknowledged.
    pub pending: bool,
}

pub fn spec_of(row: &MonitorRow) -> Result<MonitorSpec, String> {
    serde_json::from_value(row.spec.clone()).map_err(|e| format!("monitor {}: stored spec: {e}", row.name))
}

/// Version order of the repository's format.
fn compare(format: &str, a: &str, b: &str) -> Ordering {
    if format == "deb" { rr_deb::version::compare(a, b) } else { rr_rpm::vercmp::rpmvercmp(a, b) }
}

/// The upstream part of a package version: without epoch and release
/// (`1:2.0-1` → `2.0`, `1.2.3-1.el9` → `1.2.3`).
fn upstream_part(v: &str) -> &str {
    let v = v.split_once(':').map_or(v, |(_, r)| r);
    v.rsplit_once('-').map_or(v, |(u, _)| u)
}

/// Newest version of `package` in the latest snapshot of the repository.
pub async fn current_version(ctx: &Context, repository: &str, package: &str) -> Result<Option<String>, String> {
    Ok(newest_versions(ctx, repository, |name| name == package).await?.remove(package))
}

/// The packages in the latest snapshot of a repository whose names contain
/// `query` (case ignored), with the newest version of each, sorted by name.
pub async fn packages(
    ctx: &Context,
    repository: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<(String, String)>, String> {
    let query = query.to_lowercase();
    let found = newest_versions(ctx, repository, |name| name.to_lowercase().contains(&query)).await?;
    Ok(found.into_iter().take(limit).collect())
}

/// The newest upstream version of each package in the latest snapshot whose
/// name `wanted` accepts.
async fn newest_versions(
    ctx: &Context,
    repository: &str,
    wanted: impl Fn(&str) -> bool,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let repo = ctx.db.repository(repository).await.map_err(|e| e.to_string())?;
    let mut best = std::collections::BTreeMap::<String, String>::new();
    let Some(snap) = ctx.db.latest_snapshot(repo.id).await.map_err(|e| e.to_string())? else { return Ok(best) };
    let entries = ctx.db.snapshot_entries(snap.id).await.map_err(|e| e.to_string())?;
    for e in entries.iter().filter(|e| e.kind == "package") {
        let Some((name, _arch, version)) = rr_sync::diff::package_ident(&e.path) else { continue };
        if !wanted(&name) {
            continue;
        }
        let v = upstream_part(&version).to_string();
        match best.get_mut(&name) {
            Some(b) if compare(&repo.format, &v, b) != Ordering::Greater => {}
            Some(b) => *b = v,
            None => {
                best.insert(name, v);
            }
        }
    }
    Ok(best)
}

pub async fn status(ctx: &Context, row: &MonitorRow) -> Status {
    let Ok(spec) = spec_of(row) else { return Status { current: None, pending: false } };
    let current = current_version(ctx, &spec.repository, &spec.package).await.ok().flatten();
    let format = ctx.db.repository(&spec.repository).await.map(|r| r.format).unwrap_or_default();
    let pending = row.latest_version.as_deref().is_some_and(|latest| {
        current.as_deref().is_none_or(|c| compare(&format, latest, c) == Ordering::Greater)
            && row.handled_version.as_deref() != Some(latest)
    });
    Status { current, pending }
}

// ------------------------------------------------------------------- HTTP

fn client(ctx: &Context) -> Result<reqwest::Client, String> {
    rr_fetch::http::init_crypto();
    reqwest::Client::builder()
        .user_agent(ctx.config().sync.user_agent.clone())
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| format!("HTTP client: {e}"))
}

fn token(ctx: &Context, secret: Option<&Secret>, file: Option<&std::path::PathBuf>) -> Result<Option<String>, String> {
    if let Some(s) = secret {
        return s.reveal(ctx.master_key.as_ref()).map(Some).map_err(|e| format!("token: {e}"));
    }
    if let Some(f) = file {
        let t = std::fs::read_to_string(f).map_err(|e| format!("cannot read {}: {e}", f.display()))?;
        return Ok(Some(t.trim().to_string()));
    }
    Ok(None)
}

fn host(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    Some(rest.split(['/', '?', '#']).next().unwrap_or(rest))
}

async fn read_limited(r: reqwest::Response, max: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut stream = r.bytes_stream();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk.map_err(|e| e.to_string())?);
        if out.len() > max {
            return Err(format!("answer larger than {max} bytes"));
        }
    }
    Ok(out)
}

async fn send(rb: reqwest::RequestBuilder, url: &str) -> Result<reqwest::Response, String> {
    let r = rb.send().await.map_err(|e| format!("{url}: {e}"))?;
    if r.status().is_success() {
        return Ok(r);
    }
    let status = r.status();
    let body = read_limited(r, 4096).await.unwrap_or_default();
    let text = String::from_utf8_lossy(&body);
    let detail = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| text.chars().take(200).collect());
    Err(format!(
        "{url}: HTTP {status}{}",
        if detail.trim().is_empty() { String::new() } else { format!(": {}", detail.trim()) }
    ))
}

async fn get_json(client: &reqwest::Client, url: &str, auth: Option<&str>) -> Result<Value, String> {
    let mut rb = client.get(url).header("accept", "application/json, application/vnd.github+json");
    if let Some(t) = auth {
        rb = rb.bearer_auth(t);
    }
    let body = read_limited(send(rb, url).await?, MAX_JSON).await?;
    serde_json::from_slice(&body).map_err(|e| format!("{url}: not JSON: {e}"))
}

fn github_api(project_url: &str, api_url: Option<&str>) -> String {
    match api_url {
        Some(a) => a.trim_end_matches('/').to_string(),
        None => match host(project_url) {
            Some("github.com") | Some("www.github.com") => "https://api.github.com".into(),
            Some(h) => format!("https://{h}/api/v3"),
            None => "https://api.github.com".into(),
        },
    }
}

fn gitlab_api(project_url: &str, api_url: Option<&str>) -> String {
    match api_url {
        Some(a) => a.trim_end_matches('/').to_string(),
        None => {
            let scheme = project_url.split_once("://").map_or("https", |(s, _)| s);
            format!("{scheme}://{}/api/v4", host(project_url).unwrap_or_default())
        }
    }
}

/// Everything but unreserved characters (RFC 3986): `/` becomes `%2F`.
const SEGMENT: &percent_encoding::AsciiSet =
    &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

/// One path segment: a GitLab project (`group/name` → `group%2Fname`) or a
/// workflow file name.
fn gitlab_project(path: &str) -> String {
    percent_encoding::utf8_percent_encode(path, SEGMENT).to_string()
}

// --------------------------------------------------------------- versions

/// Picks the newest of `(tag, assets)` whose tag matches `pattern`.
fn newest(format: &str, pattern: &str, candidates: Vec<(String, Vec<Asset>)>) -> Result<Found, String> {
    let re = regex::Regex::new(pattern).map_err(|e| format!("pattern: {e}"))?;
    let mut best: Option<Found> = None;
    for (tag, assets) in candidates {
        let Some(c) = re.captures(&tag) else { continue };
        let Some(v) = c.name("version").or_else(|| c.get(1)) else { continue };
        let version = v.as_str().to_string();
        if version.is_empty() {
            continue;
        }
        if best.as_ref().is_none_or(|b| compare(format, &version, &b.version) == Ordering::Greater) {
            best = Some(Found { version, tag, assets });
        }
    }
    best.ok_or_else(|| format!("no release or tag matches {pattern:?}"))
}

/// Versions in a page: every match of `pattern`.
fn versions_in_page(format: &str, pattern: &str, page: &str) -> Result<Found, String> {
    let re = regex::Regex::new(pattern).map_err(|e| format!("pattern: {e}"))?;
    let mut best: Option<Found> = None;
    for c in re.captures_iter(page) {
        let Some(v) = c.name("version").or_else(|| c.get(1)) else { continue };
        let version = v.as_str().to_string();
        if !version.is_empty()
            && best.as_ref().is_none_or(|b| compare(format, &version, &b.version) == Ordering::Greater)
        {
            let tag = c.get(0).map_or(&*version, |m| m.as_str()).to_string();
            best = Some(Found { version, tag, assets: Vec::new() });
        }
    }
    best.ok_or_else(|| format!("the page has no match of {pattern:?}"))
}

fn github_releases(v: &Value, prereleases: bool, with_token: bool) -> Vec<(String, Vec<Asset>)> {
    let Some(list) = v.as_array() else { return Vec::new() };
    list.iter()
        .filter(|r| !r["draft"].as_bool().unwrap_or(false))
        .filter(|r| prereleases || !r["prerelease"].as_bool().unwrap_or(false))
        .filter_map(|r| {
            let tag = r["tag_name"].as_str()?.to_string();
            let assets = r["assets"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| {
                            // Assets of private projects are only reachable through the API.
                            let url = if with_token { x["url"].as_str() } else { x["browser_download_url"].as_str() };
                            Some(Asset { name: x["name"].as_str()?.to_string(), url: url?.to_string() })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some((tag, assets))
        })
        .collect()
}

fn gitlab_releases(v: &Value, prereleases: bool) -> Vec<(String, Vec<Asset>)> {
    let Some(list) = v.as_array() else { return Vec::new() };
    list.iter()
        .filter(|r| prereleases || !r["upcoming_release"].as_bool().unwrap_or(false))
        .filter_map(|r| {
            let tag = r["tag_name"].as_str()?.to_string();
            let assets = r["assets"]["links"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| {
                            let url = x["direct_asset_url"].as_str().or_else(|| x["url"].as_str())?;
                            Some(Asset { name: x["name"].as_str()?.to_string(), url: url.to_string() })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some((tag, assets))
        })
        .collect()
}

fn tag_names(v: &Value) -> Vec<(String, Vec<Asset>)> {
    v.as_array()
        .map(|l| l.iter().filter_map(|t| t["name"].as_str()).map(|n| (n.to_string(), Vec::new())).collect())
        .unwrap_or_default()
}

/// Asks upstream for the newest version.
pub async fn latest(ctx: &Context, spec: &MonitorSpec, format: &str) -> Result<Found, String> {
    let s = &spec.source;
    let client = client(ctx)?;
    let tok = token(ctx, s.token.as_ref(), s.token_file.as_ref())?;
    let pattern = s.pattern.as_deref().unwrap_or(DEFAULT_TAG_PATTERN);
    let path = project_path(&s.url).unwrap_or_default();
    match s.kind {
        SourceKind::GithubRelease | SourceKind::GithubTag => {
            let api = github_api(&s.url, s.api_url.as_deref());
            let what = if s.kind == SourceKind::GithubRelease { "releases" } else { "tags" };
            let v = get_json(&client, &format!("{api}/repos/{path}/{what}?per_page=100"), tok.as_deref()).await?;
            let list = if s.kind == SourceKind::GithubRelease {
                github_releases(&v, s.prereleases, tok.is_some())
            } else {
                tag_names(&v)
            };
            newest(format, pattern, list)
        }
        SourceKind::GitlabRelease | SourceKind::GitlabTag => {
            let api = gitlab_api(&s.url, s.api_url.as_deref());
            let id = gitlab_project(&path);
            let what = if s.kind == SourceKind::GitlabRelease { "releases" } else { "repository/tags" };
            let v = get_json(&client, &format!("{api}/projects/{id}/{what}?per_page=100"), tok.as_deref()).await?;
            let list =
                if s.kind == SourceKind::GitlabRelease { gitlab_releases(&v, s.prereleases) } else { tag_names(&v) };
            newest(format, pattern, list)
        }
        SourceKind::Regex => {
            let mut rb = client.get(&s.url);
            if let Some(t) = &tok {
                rb = rb.bearer_auth(t);
            }
            let body = read_limited(send(rb, &s.url).await?, MAX_PAGE).await?;
            versions_in_page(format, pattern, &String::from_utf8_lossy(&body))
        }
    }
}

// ----------------------------------------------------------------- checks

/// Monitors being checked or acted on, so that the scheduler and a button
/// don't do the same twice.
static BUSY: Mutex<Option<HashSet<String>>> = Mutex::new(None);

struct Busy(String);

impl Busy {
    fn take(name: &str) -> Option<Self> {
        let mut g = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        g.get_or_insert_with(HashSet::new).insert(name.to_string()).then(|| Self(name.to_string()))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        let mut g = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = g.as_mut() {
            s.remove(&self.0);
        }
    }
}

/// Checks one monitor; for `notify: false` runs the action for a new
/// version. Returns the updated row.
pub async fn check(runner: &JobRunner, name: &str) -> Result<MonitorRow, String> {
    let ctx = runner.context();
    let _busy = Busy::take(name).ok_or_else(|| format!("monitor {name} is being checked already"))?;
    let row = ctx.db.monitor(name).await.map_err(|e| e.to_string())?;
    let spec = spec_of(&row)?;
    let format = match ctx.db.repository(&spec.repository).await {
        Ok(r) => r.format,
        Err(e) => {
            let msg = format!("repository {}: {e}", spec.repository);
            let _ = ctx.db.record_monitor_check(name, CheckResult::Failed(&msg)).await;
            return Err(msg);
        }
    };
    match latest(ctx, &spec, &format).await {
        Ok(found) => {
            let assets = serde_json::to_value(&found.assets).unwrap_or(Value::Null);
            ctx.db
                .record_monitor_check(
                    name,
                    CheckResult::Found { version: &found.version, tag: &found.tag, assets: &assets },
                )
                .await
                .map_err(|e| e.to_string())?;
        }
        Err(e) => {
            warn!(monitor = name, "check failed: {e}");
            ctx.db.record_monitor_check(name, CheckResult::Failed(&e)).await.map_err(|e| e.to_string())?;
            return ctx.db.monitor(name).await.map_err(|e| e.to_string());
        }
    }
    let row = ctx.db.monitor(name).await.map_err(|e| e.to_string())?;
    let st = status(ctx, &row).await;
    if st.pending {
        info!(monitor = name, version = row.latest_version.as_deref().unwrap_or(""), "new version upstream");
        if !spec.notify && spec.action.is_some() {
            act(runner, &row, &spec, &format!("monitor:{name}")).await.ok();
        }
    }
    ctx.db.monitor(name).await.map_err(|e| e.to_string())
}

/// Runs the action for the newest version found (the "run" button).
pub async fn run(runner: &JobRunner, name: &str, by: &str) -> Result<String, String> {
    let ctx = runner.context();
    let _busy = Busy::take(name).ok_or_else(|| format!("monitor {name} is busy; try again in a moment"))?;
    let row = ctx.db.monitor(name).await.map_err(|e| e.to_string())?;
    let spec = spec_of(&row)?;
    if spec.action.is_none() {
        return Err(format!("monitor {name} has no action"));
    }
    if row.latest_version.is_none() {
        return Err(format!("monitor {name} has found no version yet; check it first"));
    }
    act(runner, &row, &spec, by).await
}

/// Runs the action and records the outcome.
async fn act(runner: &JobRunner, row: &MonitorRow, spec: &MonitorSpec, by: &str) -> Result<String, String> {
    let ctx = runner.context();
    let version = row.latest_version.clone().unwrap_or_default();
    let tag = row.latest_tag.clone().unwrap_or_else(|| version.clone());
    let result = action(runner, row, spec, &version, &tag).await;
    let details = json!({"version": version, "action": spec.action.as_ref().map(MonitorAction::kind)});
    match &result {
        Ok(what) => {
            info!(monitor = row.name, version, "action: {what}");
            let _ = ctx.db.set_monitor_handled(&row.name, &version, by).await;
            let _ = ctx
                .db
                .audit(by, "monitor.action", Some(&row.name), None, &json!({"result": what, "details": details}))
                .await;
        }
        Err(e) => {
            warn!(monitor = row.name, version, "action failed: {e}");
            let _ = ctx.db.set_monitor_error(&row.name, Some(&format!("action for {version}: {e}"))).await;
            let _ = ctx
                .db
                .audit(by, "monitor.action.failed", Some(&row.name), None, &json!({"error": e, "details": details}))
                .await;
        }
    }
    result
}

async fn action(
    runner: &JobRunner,
    row: &MonitorRow,
    spec: &MonitorSpec,
    version: &str,
    tag: &str,
) -> Result<String, String> {
    let ctx = runner.context();
    let vars =
        [("version", version), ("tag", tag), ("package", spec.package.as_str()), ("monitor", spec.name.as_str())];
    let client = client(ctx)?;
    match spec.action.as_ref().ok_or("no action")? {
        MonitorAction::Download { assets, urls, replace } => {
            let mut files: Vec<Asset> = Vec::new();
            if let Some(p) = assets {
                let re = regex::Regex::new(p).map_err(|e| format!("assets: {e}"))?;
                let found: Vec<Asset> = serde_json::from_value(row.assets.clone()).unwrap_or_default();
                files.extend(found.into_iter().filter(|a| re.is_match(&a.name)));
                if files.is_empty() {
                    return Err(format!("no asset of {tag} matches {p:?}"));
                }
            }
            for u in urls {
                let url = expand(u, &vars);
                let name =
                    url.rsplit('/').next().unwrap_or_default().split(['?', '#']).next().unwrap_or_default().to_string();
                files.push(Asset { name, url });
            }
            download_and_upload(runner, &client, spec, &files, *replace).await
        }
        MonitorAction::GithubWorkflow { url, workflow, git_ref, inputs, api_url, token: t, token_file } => {
            let project = url.as_deref().unwrap_or(&spec.source.url);
            let path = project_path(project).ok_or("no project in url")?;
            let api = github_api(project, api_url.as_deref());
            let tok = token(ctx, t.as_ref(), token_file.as_ref())?.ok_or("no token")?;
            let inputs: serde_json::Map<String, Value> =
                inputs.iter().map(|(k, v)| (k.clone(), Value::String(expand(v, &vars)))).collect();
            let target = format!("{api}/repos/{path}/actions/workflows/{}/dispatches", gitlab_project(workflow));
            let body = json!({"ref": expand(git_ref, &vars), "inputs": inputs});
            send(
                client
                    .post(&target)
                    .bearer_auth(&tok)
                    .header("accept", "application/vnd.github+json")
                    .header("x-github-api-version", "2022-11-28")
                    .json(&body),
                &target,
            )
            .await?;
            Ok(format!("workflow {workflow} of {path} started"))
        }
        MonitorAction::GitlabPipeline { url, git_ref, variables, api_url, token: t, token_file } => {
            let project = url.as_deref().unwrap_or(&spec.source.url);
            let path = project_path(project).ok_or("no project in url")?;
            let api = gitlab_api(project, api_url.as_deref());
            let tok = token(ctx, t.as_ref(), token_file.as_ref())?.ok_or("no token")?;
            let mut form = vec![("token".to_string(), tok), ("ref".to_string(), expand(git_ref, &vars))];
            for (k, v) in variables {
                form.push((format!("variables[{k}]"), expand(v, &vars)));
            }
            let target = format!("{api}/projects/{}/trigger/pipeline", gitlab_project(&path));
            let r = send(client.post(&target).form(&form), &target).await?;
            let v: Value = serde_json::from_slice(&read_limited(r, MAX_JSON).await?).unwrap_or(Value::Null);
            Ok(match v["web_url"].as_str() {
                Some(u) => format!("pipeline {} of {path} started: {u}", v["id"]),
                None => format!("pipeline of {path} started"),
            })
        }
    }
}

/// Downloads `files` into a temporary upload directory and queues an
/// upload job for the monitor's repository.
async fn download_and_upload(
    runner: &JobRunner,
    client: &reqwest::Client,
    spec: &MonitorSpec,
    files: &[Asset],
    replace: bool,
) -> Result<String, String> {
    let ctx = runner.context();
    for f in files {
        if f.name.is_empty() || f.name.starts_with('.') || !(f.name.ends_with(".rpm") || f.name.ends_with(".deb")) {
            return Err(format!("{}: expected a .rpm or .deb file", f.url));
        }
    }
    // The source's token only goes to the source's own host.
    let tok = token(ctx, spec.source.token.as_ref(), spec.source.token_file.as_ref())?;
    let own_hosts: Vec<&str> = [Some(spec.source.url.as_str()), spec.source.api_url.as_deref()]
        .into_iter()
        .flatten()
        .filter_map(host)
        .chain(spec.source.kind.is_github().then_some("api.github.com"))
        .collect();
    let mut rnd = [0u8; 8];
    getrandom::fill(&mut rnd).map_err(|e| e.to_string())?;
    let dir =
        ctx.paths.tmp.join(format!("upload-monitor-{}", rnd.iter().map(|b| format!("{b:02x}")).collect::<String>()));
    tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
    let mut paths = Vec::new();
    let result: Result<(), String> = async {
        for (i, f) in files.iter().enumerate() {
            let mut rb = client.get(&f.url).header("accept", "application/octet-stream");
            if let Some(t) = &tok
                && host(&f.url).is_some_and(|h| own_hosts.contains(&h))
            {
                rb = rb.bearer_auth(t);
            }
            let r = send(rb.timeout(Duration::from_secs(3600)), &f.url).await?;
            let path = dir.join(format!("{i}-{}", f.name));
            let mut out = tokio::fs::File::create(&path).await.map_err(|e| e.to_string())?;
            if r.content_length().is_some_and(|n| n > MAX_PACKAGE) {
                return Err(format!("{}: larger than {MAX_PACKAGE} bytes", f.url));
            }
            let mut stream = r.bytes_stream();
            let mut size = 0u64;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| format!("{}: {e}", f.url))?;
                size += chunk.len() as u64;
                if size > MAX_PACKAGE {
                    return Err(format!("{}: larger than {MAX_PACKAGE} bytes", f.url));
                }
                out.write_all(&chunk).await.map_err(|e| e.to_string())?;
            }
            out.flush().await.map_err(|e| e.to_string())?;
            paths.push(path);
        }
        Ok(())
    }
    .await;
    if let Err(e) = result {
        let _ = tokio::fs::remove_dir_all(&dir).await;
        return Err(e);
    }
    let job = runner
        .submit(JobSpec::Upload { files: paths, replace }, Some(&spec.repository), &format!("monitor:{}", spec.name))
        .await
        .map_err(|e| e.to_string())?;
    Ok(format!("{} file(s) downloaded, upload job #{job} queued", files.len()))
}

/// Acknowledges the version a monitor found: no action, no entry.
pub async fn acknowledge(ctx: &Context, name: &str, version: &str, by: &str) -> Result<(), String> {
    let row = ctx.db.monitor(name).await.map_err(|e| e.to_string())?;
    if row.latest_version.as_deref() != Some(version) {
        return Err(format!(
            "monitor {name} has found {} meanwhile",
            row.latest_version.as_deref().unwrap_or("nothing")
        ));
    }
    ctx.db.set_monitor_handled(name, version, by).await.map_err(|e| e.to_string())?;
    let _ = ctx.db.audit(by, "monitor.acknowledge", Some(name), None, &json!({"version": version})).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(upstream_part("1.2.3-1.el9"), "1.2.3");
        assert_eq!(upstream_part("1:2.0-1"), "2.0");
        assert_eq!(upstream_part("2.0"), "2.0");
        let c = |t: &[&str]| t.iter().map(|t| (t.to_string(), Vec::new())).collect::<Vec<_>>();
        let f =
            newest("rpm", DEFAULT_TAG_PATTERN, c(&["v0.9.0", "v0.10.0", "nightly", "v0.2.0", "release-0.10.1-rc1"]))
                .unwrap();
        assert_eq!((f.version.as_str(), f.tag.as_str()), ("0.10.0", "v0.10.0"));
        assert!(newest("rpm", DEFAULT_TAG_PATTERN, c(&["nightly"])).is_err());
        let f =
            newest("deb", r"^(?P<version>\d+\.\d+)-stable$", c(&["1.9-stable", "1.10-stable", "2.0-beta"])).unwrap();
        assert_eq!(f.version, "1.10");
        let page = r#"<a href="tool-1.9.2.x86_64.rpm">x</a> <a href="tool-1.10.0.x86_64.rpm">"#;
        let f = versions_in_page("rpm", r"tool-([0-9.]+)\.x86_64\.rpm", page).unwrap();
        assert_eq!((f.version.as_str(), f.tag.as_str()), ("1.10.0", "tool-1.10.0.x86_64.rpm"));
    }

    #[test]
    fn api_answers() {
        let gh = json!([
            {"tag_name": "v2.0.0", "draft": true, "prerelease": false, "assets": []},
            {"tag_name": "v1.1.0-rc1", "draft": false, "prerelease": true, "assets": []},
            {"tag_name": "v1.0.0", "draft": false, "prerelease": false,
             "assets": [{"name": "a-1.0.0.rpm", "url": "https://api/x/1", "browser_download_url": "https://dl/a-1.0.0.rpm"}]}
        ]);
        let r = github_releases(&gh, false, false);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].1[0].url, "https://dl/a-1.0.0.rpm");
        assert_eq!(github_releases(&gh, true, true).len(), 2);
        assert_eq!(github_releases(&gh, false, true)[0].1[0].url, "https://api/x/1");
        let gl = json!([
            {"tag_name": "v3.0", "upcoming_release": true, "assets": {"links": []}},
            {"tag_name": "v2.9", "assets": {"links": [{"name": "p.deb", "url": "https://u", "direct_asset_url": "https://d"}]}}
        ]);
        let r = gitlab_releases(&gl, false);
        assert_eq!(r, vec![("v2.9".to_string(), vec![Asset { name: "p.deb".into(), url: "https://d".into() }])]);
        assert_eq!(tag_names(&json!([{"name": "v1"}, {"x": 1}])).len(), 1);
        assert_eq!(github_api("https://github.com/o/p", None), "https://api.github.com");
        assert_eq!(github_api("https://ghe.example/o/p", None), "https://ghe.example/api/v3");
        assert_eq!(gitlab_api("http://gl.example/g/p", None), "http://gl.example/api/v4");
        assert_eq!(gitlab_project("g/sub/my.p"), "g%2Fsub%2Fmy.p");
        assert_eq!(host("https://h.example:8443/x?y"), Some("h.example:8443"));
    }
}
