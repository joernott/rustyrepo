//! Remote mode: the CLI talks to a running daemon through the REST API
//! (`--server URL` or `RUSTYREPO_SERVER`). The token comes from
//! `RUSTYREPO_TOKEN` or from `rustyrepo login` (stored per server in
//! `~/.config/rustyrepo/credentials.json`).

use std::process::ExitCode;

use anyhow::{Context as _, Result, anyhow, bail};
use futures_util::StreamExt;
use reqwest::{Method, StatusCode};
use rr_core::time::to_rfc3339;
use serde_json::{Value, json};

use crate::cli::{
    Command, ContentUserCommand, JobCommand, KeyCommand, LoginArgs, PublicationCommand, RemoteCommand, RepoCommand,
    SessionCommand, SnapshotCommand, TokenCommand,
};
use crate::commands::{Output, read_secret, table};

/// Tokens from `rustyrepo login`, per server.
mod credentials {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use anyhow::{Context as _, Result};
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct Credential {
        pub token: String,
        pub id: i64,
        pub principal: String,
        pub expires_at: i64,
    }

    fn path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("rustyrepo/credentials.json"))
    }

    fn load_all() -> BTreeMap<String, Credential> {
        path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn save_all(all: &BTreeMap<String, Credential>) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let p = path().context("no home directory for the credentials file")?;
        std::fs::create_dir_all(p.parent().expect("has parent"))?;
        let tmp = p.with_extension("tmp");
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(all)?)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &p).with_context(|| format!("writing {}", p.display()))?;
        Ok(())
    }

    /// A stored, unexpired token for `server`.
    pub fn get(server: &str) -> Option<Credential> {
        load_all().remove(server).filter(|c| c.expires_at > rr_core::time::now())
    }

    pub fn set(server: &str, c: Credential) -> Result<()> {
        let mut all = load_all();
        all.insert(server.to_string(), c);
        save_all(&all)
    }

    pub fn remove(server: &str) -> Result<Option<Credential>> {
        let mut all = load_all();
        let c = all.remove(server);
        if c.is_some() {
            save_all(&all)?;
        }
        Ok(c)
    }
}

fn server_key(server: &str) -> String {
    server.trim_end_matches('/').to_string()
}

/// Warns when credentials would go over plain HTTP to another host.
fn warn_cleartext(server: &str) {
    if cleartext_remote(server) {
        eprintln!("warning: {server} is plain HTTP; tokens and passwords cross the network unencrypted");
    }
}

fn cleartext_remote(server: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(server) else { return false };
    let host = u.host_str().unwrap_or("").trim_start_matches('[').trim_end_matches(']');
    let local =
        host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    u.scheme() == "http" && !local
}

fn http() -> Result<reqwest::Client> {
    rr_fetch::http::init_crypto();
    Ok(reqwest::Client::builder().user_agent(concat!("rustyrepo-cli/", env!("CARGO_PKG_VERSION"))).build()?)
}

async fn error_text(r: reqwest::Response) -> String {
    let status = r.status();
    let text = r.text().await.unwrap_or_default();
    let msg =
        serde_json::from_str::<Value>(&text).ok().and_then(|v| v["error"].as_str().map(str::to_string)).unwrap_or(text);
    format!("{status}: {msg}")
}

fn store_login(server: &str, v: &Value) -> Result<()> {
    let c = credentials::Credential {
        token: v["token"].as_str().context("no token in the response")?.to_string(),
        id: v["id"].as_i64().unwrap_or_default(),
        principal: v["principal"].as_str().unwrap_or_default().to_string(),
        expires_at: v["expires_at"].as_i64().unwrap_or_default(),
    };
    credentials::set(&server_key(server), c.clone())?;
    println!("logged in as {} ({}) until {}", c.principal, v["role"].as_str().unwrap_or("?"), to_rfc3339(c.expires_at));
    Ok(())
}

/// `rustyrepo login`
pub async fn login(server: &str, a: LoginArgs) -> Result<ExitCode> {
    let http = http()?;
    let base = server_key(server);
    warn_cleartext(&base);
    if a.oidc {
        let r = http
            .post(format!("{base}/api/v1/auth/oidc/device"))
            .json(&json!({"token_name": a.name}))
            .send()
            .await
            .with_context(|| format!("connecting to {base}"))?;
        if !r.status().is_success() {
            bail!("{}", error_text(r).await);
        }
        let d: Value = r.json().await?;
        match d["verification_uri_complete"].as_str() {
            Some(u) => eprintln!("Open {u}\nand confirm the code {}", d["user_code"].as_str().unwrap_or_default()),
            None => eprintln!(
                "Open {} and enter the code {}",
                d["verification_uri"].as_str().unwrap_or_default(),
                d["user_code"].as_str().unwrap_or_default()
            ),
        }
        let mut interval = d["interval"].as_u64().unwrap_or(5).max(1);
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(d["expires_in"].as_u64().unwrap_or(600));
        while std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
            let r = http
                .post(format!("{base}/api/v1/auth/oidc/device/poll"))
                .json(&json!({"handle": d["handle"]}))
                .send()
                .await?;
            match r.status() {
                StatusCode::OK => {
                    store_login(server, &r.json().await?)?;
                    return Ok(ExitCode::SUCCESS);
                }
                StatusCode::ACCEPTED => {
                    let v: Value = r.json().await.unwrap_or_default();
                    if v["status"] == "slow_down" {
                        interval += 5;
                    }
                }
                _ => bail!("{}", error_text(r).await),
            }
        }
        bail!("the device login expired");
    }
    let username = match a.username.or_else(|| std::env::var("USER").ok()) {
        Some(u) => u,
        None => bail!("give --username"),
    };
    let password = read_secret(&format!("Password for {username}"), 1)?;
    let mut token = json!({"name": a.name});
    if let Some(e) = &a.expires {
        token["expires_in"] = json!(e);
    }
    let r = http
        .post(format!("{base}/api/v1/auth/login"))
        .json(&json!({"username": username, "password": password, "token": token}))
        .send()
        .await
        .with_context(|| format!("connecting to {base}"))?;
    if !r.status().is_success() {
        bail!("{}", error_text(r).await);
    }
    store_login(server, &r.json().await?)?;
    Ok(ExitCode::SUCCESS)
}

/// `rustyrepo logout`: revokes the stored token and forgets it.
pub async fn logout(server: &str, _env_token: Option<String>) -> Result<ExitCode> {
    let Some(c) = credentials::remove(&server_key(server))? else {
        println!("not logged in to {server}");
        return Ok(ExitCode::SUCCESS);
    };
    let r = http()?
        .delete(format!("{}/api/v1/auth/tokens/{}", server_key(server), c.id))
        .bearer_auth(&c.token)
        .send()
        .await;
    match r {
        Ok(r) if r.status().is_success() || r.status() == StatusCode::UNAUTHORIZED => {}
        Ok(r) => eprintln!("warning: revoking the token: {}", error_text(r).await),
        Err(e) => eprintln!("warning: revoking the token: {e}"),
    }
    println!("logged out of {server}");
    Ok(ExitCode::SUCCESS)
}

pub struct Api {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl Api {
    pub fn new(server: &str, token: Option<String>) -> Result<Self> {
        rr_fetch::http::init_crypto();
        let token = token.or_else(|| credentials::get(&server_key(server)).map(|c| c.token)).ok_or_else(|| {
            anyhow!("not logged in: run `rustyrepo login`, or set RUSTYREPO_TOKEN to a service-account token")
        })?;
        let http =
            reqwest::Client::builder().user_agent(concat!("rustyrepo-cli/", env!("CARGO_PKG_VERSION"))).build()?;
        warn_cleartext(server);
        Ok(Self { base: server.trim_end_matches('/').to_string(), token, http })
    }

    fn req(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.http.request(method, format!("{}/api/v1{path}", self.base)).bearer_auth(&self.token)
    }

    async fn send(&self, rb: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let r = rb.send().await.with_context(|| format!("connecting to {}", self.base))?;
        if r.status().is_success() {
            return Ok(r);
        }
        let status = r.status();
        let text = r.text().await.unwrap_or_default();
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_string))
            .unwrap_or(text);
        if status == StatusCode::UNAUTHORIZED {
            bail!("{status}: {msg} (log in again with `rustyrepo login`, or check RUSTYREPO_TOKEN)");
        }
        bail!("{status}: {msg}")
    }

    async fn get(&self, path: &str) -> Result<Value> {
        Ok(self.send(self.req(Method::GET, path)).await?.json().await?)
    }

    async fn text(&self, path: &str) -> Result<String> {
        Ok(self.send(self.req(Method::GET, path)).await?.text().await?)
    }

    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        let r = self.send(self.req(Method::POST, path).json(&body)).await?;
        Ok(r.json().await.unwrap_or(Value::Null))
    }

    async fn delete(&self, path: &str) -> Result<()> {
        self.send(self.req(Method::DELETE, path)).await?;
        Ok(())
    }

    /// Streams the job log to stderr until the job ends; returns the job.
    pub async fn follow(&self, job: i64, quiet: bool) -> Result<Value> {
        let r = self.send(self.req(Method::GET, &format!("/jobs/{job}/events"))).await?;
        let mut stream = r.bytes_stream();
        let mut buf = String::new();
        while let Some(chunk) = stream.next().await {
            buf.push_str(&String::from_utf8_lossy(&chunk?));
            while let Some(i) = buf.find("\n\n") {
                let block: String = buf.drain(..i + 2).collect();
                let mut event = "message";
                let mut data = Vec::new();
                for line in block.lines() {
                    if let Some(e) = line.strip_prefix("event:") {
                        event = if e.trim() == "end" {
                            "end"
                        } else if e.trim() == "log" {
                            "log"
                        } else {
                            "other"
                        };
                    } else if let Some(d) = line.strip_prefix("data:") {
                        data.push(d.strip_prefix(' ').unwrap_or(d));
                    }
                }
                match event {
                    "log" if !quiet => eprintln!("{}", data.join("\n")),
                    "end" => return Ok(serde_json::from_str(&data.join("\n")).unwrap_or(Value::Null)),
                    _ => {}
                }
            }
        }
        // Stream ended without `end` (daemon restarted): ask directly.
        self.get(&format!("/jobs/{job}")).await
    }
}

fn job_ok(j: &Value) -> bool {
    matches!(j["state"].as_str(), Some("succeeded" | "warning"))
}

fn print_job_result(name: &str, j: &Value) {
    let state = j["state"].as_str().unwrap_or("?");
    let id = j["id"].as_i64().unwrap_or_default();
    let s = &j["stats"];
    let n = |v: &Value| v.as_u64().unwrap_or_default();
    if matches!(state, "succeeded" | "failed") && s["trees_removed"].is_number() {
        let verb = if j["params"]["dry_run"] == true { "would remove" } else { "removed" };
        println!(
            "{name}: job #{id} {state}: {verb} {} trees, {} of {} blobs ({}), {} temp files; purged {} jobs",
            s["trees_removed"],
            s["blobs"]["removed"],
            s["blobs"]["total"],
            rr_sync::report::human_bytes(n(&s["blobs"]["bytes_removed"])),
            s["tmp_files_removed"],
            s["jobs_purged"]
        );
        return;
    }
    if matches!(state, "succeeded" | "failed") && s["checked"].is_number() {
        let list = |k: &str| s[k].as_array().cloned().unwrap_or_default();
        let (corrupt, missing) = (list("corrupt"), list("missing"));
        println!(
            "{name}: job #{id} {state}: checked {} blobs ({}), {} corrupt, {} missing",
            s["checked"],
            rr_sync::report::human_bytes(n(&s["bytes"])),
            corrupt.len(),
            missing.len()
        );
        for c in corrupt {
            println!("  corrupt: {}", c.as_str().unwrap_or_default());
        }
        for m in missing {
            println!("  missing: {}", m.as_str().unwrap_or_default());
        }
        return;
    }
    match state {
        "succeeded" | "warning" => {
            if s["packages"].is_number() {
                println!(
                    "{name}: job #{id} {state}: {} packages, {} files, downloaded {} files",
                    s["packages"], s["files"], s["downloaded_files"]
                );
            } else {
                println!("{name}: job #{id} {state}");
            }
            for w in s["warnings"].as_array().into_iter().flatten() {
                println!("  warning: {}", w.as_str().unwrap_or_default());
            }
        }
        _ => eprintln!("{name}: job #{id} {state}: {}", j["error"].as_str().unwrap_or_default()),
    }
}

fn print_json(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn ts(v: &Value) -> String {
    v.as_i64().map(to_rfc3339).unwrap_or("-".into())
}

pub async fn dispatch(api: &Api, cmd: Command, out: &Output) -> Result<ExitCode> {
    match cmd {
        Command::Status => {
            let s = api.get("/status").await?;
            if out.json {
                print_json(&s);
            } else {
                println!(
                    "rustyrepo {} up {}s, {} repositories, running jobs {}, queued {}",
                    s["version"].as_str().unwrap_or("?"),
                    s["uptime_seconds"],
                    s["repositories"],
                    s["jobs_running"],
                    s["jobs_queued"]
                );
            }
        }
        Command::Sync(a) => {
            let names: Vec<String> = if a.all {
                api.get("/repositories")
                    .await?
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|r| r["repository"]["spec"]["remotes"].as_array().is_some_and(|x| !x.is_empty()))
                    .filter_map(|r| r["repository"]["name"].as_str().map(str::to_string))
                    .collect()
            } else {
                a.repos.clone()
            };
            if names.is_empty() {
                bail!("name at least one repository, or use --all");
            }
            let mut jobs = Vec::new();
            for n in &names {
                let r = api.post(&format!("/repositories/{n}/sync"), json!({"force": a.force})).await?;
                let id = r["job"].as_i64().unwrap_or_default();
                eprintln!("{n}: queued job #{id}");
                jobs.push((n.clone(), id));
            }
            if a.no_wait {
                if out.json {
                    print_json(&json!(
                        jobs.iter().map(|(n, j)| json!({"repository": n, "job": j})).collect::<Vec<_>>()
                    ));
                }
                return Ok(ExitCode::SUCCESS);
            }
            let mut failed = 0;
            let mut results = Vec::new();
            for (n, id) in jobs {
                let j = api.follow(id, names.len() > 1 || out.json).await?;
                if !job_ok(&j) {
                    failed += 1;
                }
                if !out.json {
                    print_job_result(&n, &j);
                }
                results.push(j);
            }
            if out.json {
                print_json(&Value::Array(results));
            }
            return Ok(if failed > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS });
        }
        Command::Upload { repo, files, replace } => {
            let mut form = reqwest::multipart::Form::new();
            for f in &files {
                let data = tokio::fs::read(f).await.with_context(|| format!("reading {}", f.display()))?;
                let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                form = form.part("file", reqwest::multipart::Part::bytes(data).file_name(name));
            }
            let r = api
                .send(api.req(Method::POST, &format!("/repositories/{repo}/uploads?replace={replace}")).multipart(form))
                .await?
                .json::<Value>()
                .await?;
            return wait_job(api, &repo, r["job"].as_i64().unwrap_or_default(), out).await;
        }
        Command::Remove { repo, patterns } => {
            let r = api.post(&format!("/repositories/{repo}/uploads/remove"), json!({"patterns": patterns})).await?;
            return wait_job(api, &repo, r["job"].as_i64().unwrap_or_default(), out).await;
        }
        Command::Gc(a) => {
            if a.grace != "1h" {
                bail!("--grace is not supported with --server; the daemon always keeps unreferenced data for 1h");
            }
            let r = api.post("/maintenance/gc", json!({"dry_run": a.dry_run})).await?;
            return wait_job(api, "gc", r["job"].as_i64().unwrap_or_default(), out).await;
        }
        Command::Verify => {
            let r = api.post("/maintenance/verify", json!({})).await?;
            return wait_job(api, "verify", r["job"].as_i64().unwrap_or_default(), out).await;
        }
        Command::Closure(a) => {
            let mut q = format!(
                "/repositories/{}/closure?newest={}&lookaside={}",
                url_escape(&a.repo),
                a.newest,
                url_escape(&a.lookaside.join(","))
            );
            if let Some(s) = a.snapshot {
                q.push_str(&format!("&snapshot={s}"));
            }
            let r = api.get(&q).await?;
            if out.json {
                print_json(&r);
            } else {
                crate::commands::print_closure(&r);
            }
            return Ok(if r["unresolved"].as_array().is_some_and(|u| !u.is_empty()) {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            });
        }
        Command::Usage => {
            let r = api.get("/maintenance/usage").await?;
            if out.json {
                print_json(&r);
            } else {
                crate::commands::print_usage(&r);
            }
        }
        Command::Job { command } => match command {
            JobCommand::List { repo, limit } => {
                let q = match &repo {
                    Some(r) => format!("/jobs?limit={limit}&repository={r}"),
                    None => format!("/jobs?limit={limit}"),
                };
                let jobs = api.get(&q).await?;
                if out.json {
                    print_json(&jobs);
                } else {
                    let rows = jobs
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|j| {
                            vec![
                                j["id"].to_string(),
                                j["kind"].as_str().unwrap_or_default().into(),
                                j["repository"].as_str().unwrap_or("-").into(),
                                j["state"].as_str().unwrap_or_default().into(),
                                ts(&j["started_at"]),
                                j["requested_by"].as_str().unwrap_or_default().into(),
                                j["error"].as_str().unwrap_or_default().into(),
                            ]
                        })
                        .collect();
                    table(&["ID", "KIND", "REPO", "STATE", "STARTED", "BY", "ERROR"], rows);
                }
            }
            JobCommand::Show { id } => print_json(&api.get(&format!("/jobs/{id}")).await?),
            JobCommand::Log { id, follow } => {
                if follow {
                    let j = api.follow(id, false).await?;
                    return Ok(if job_ok(&j) { ExitCode::SUCCESS } else { ExitCode::FAILURE });
                }
                print!("{}", api.text(&format!("/jobs/{id}/log")).await?);
            }
            JobCommand::Cancel { id } => {
                api.post(&format!("/jobs/{id}/cancel"), json!({})).await?;
                println!("cancelled job #{id}");
            }
        },
        Command::Publish { path, source } => {
            let r = api
                .send(api.req(Method::PUT, &format!("/publications/{path}")).json(&json!({"source": source})))
                .await?;
            let v: Value = r.json().await?;
            println!("published snapshot #{} at {path}", v["snapshot"]);
        }
        Command::Unpublish { path } => {
            api.delete(&format!("/publications/{path}")).await?;
            println!("unpublished {path}");
        }
        Command::Publication { command: PublicationCommand::List } => print_json(&api.get("/publications").await?),
        Command::Apply(a) => {
            let Some(file) = &a.file else { bail!("apply --server needs -f FILE") };
            // Sent as JSON, so that a directory of YAML files works too.
            let declared = rr_core::config_load::load(file)?.declared;
            let r = api
                .send(
                    api.req(Method::POST, &format!("/apply?dry_run={}", a.dry_run))
                        .header("content-type", "application/json")
                        .body(serde_json::to_string(&declared)?),
                )
                .await?
                .json::<Value>()
                .await?;
            if out.json {
                print_json(&r);
            } else {
                let mut n = 0;
                for c in r["changes"].as_array().into_iter().flatten() {
                    if c["action"] != "unchanged" {
                        n += 1;
                    }
                    println!(
                        "{:<10} {:<11} {}",
                        c["action"].as_str().unwrap_or(""),
                        c["kind"].as_str().unwrap_or(""),
                        c["name"].as_str().unwrap_or("")
                    );
                }
                println!("{n} changes{}", if a.dry_run { " (dry run)" } else { "" });
            }
        }
        Command::Export { toml } => {
            print!("{}", api.text(if toml { "/export?format=toml" } else { "/export" }).await?)
        }
        Command::Repo { command } => match command {
            RepoCommand::List => {
                let repos = api.get("/repositories").await?;
                if out.json {
                    print_json(&repos);
                } else {
                    let rows = repos
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|r| {
                            let s = &r["latest_snapshot"];
                            let j = &r["last_job"];
                            vec![
                                r["repository"]["name"].as_str().unwrap_or_default().into(),
                                r["repository"]["format"].as_str().unwrap_or_default().into(),
                                r["repository"]["strategy"].as_str().unwrap_or_default().into(),
                                s["id"].as_i64().map(|i| format!("#{i}")).unwrap_or("-".into()),
                                if j.is_null() {
                                    "-".into()
                                } else {
                                    format!("{} {}", j["state"].as_str().unwrap_or(""), ts(&j["finished_at"]))
                                },
                            ]
                        })
                        .collect();
                    table(&["NAME", "TYPE", "STRATEGY", "SNAPSHOT", "LAST JOB"], rows);
                }
            }
            RepoCommand::Show { name } => print_json(&api.get(&format!("/repositories/{name}")).await?),
            RepoCommand::Uploads { name } => print_json(&api.get(&format!("/repositories/{name}/uploads")).await?),
            RepoCommand::Delete { name } => {
                api.delete(&format!("/repositories/{name}")).await?;
                println!("deleted repository {name}");
            }
        },
        Command::Remote { command } => match command {
            RemoteCommand::List => print_json(&api.get("/remotes").await?),
            RemoteCommand::Show { name } => print_json(&api.get(&format!("/remotes/{name}")).await?),
            RemoteCommand::Skips { name } => print_json(&api.get(&format!("/remotes/{name}/skips")).await?),
            RemoteCommand::Recheck { name } => {
                let r = api.post(&format!("/remotes/{name}/recheck"), json!({})).await?;
                println!("{} skipped packages will be requested again at the next sync of {name}", r["expired"]);
            }
            RemoteCommand::Test { name } => {
                let r = api.post(&format!("/remotes/{name}/test"), json!({})).await?;
                if r["ok"] != true {
                    bail!("{name}: {}", r["error"].as_str().unwrap_or("connection test failed"));
                }
                print_json(&r["report"]);
            }
            RemoteCommand::Delete { name } => {
                api.delete(&format!("/remotes/{name}")).await?;
                println!("deleted remote {name}");
            }
        },
        Command::Snapshot { command } => match command {
            SnapshotCommand::List { repo } => print_json(&api.get(&format!("/repositories/{repo}/snapshots")).await?),
            SnapshotCommand::Show { id, files } => {
                print_json(&api.get(&format!("/snapshots/{id}?files={files}")).await?)
            }
            SnapshotCommand::Delete { id } => {
                api.delete(&format!("/snapshots/{id}")).await?;
                println!("deleted snapshot #{id}");
            }
            SnapshotCommand::Diff { id, base } => {
                let q = base.map(|b| format!("?base={b}")).unwrap_or_default();
                print_json(&api.get(&format!("/snapshots/{id}/diff{q}")).await?)
            }
        },
        Command::Key { command } => match command {
            KeyCommand::List => print_json(&api.get("/keys").await?),
            KeyCommand::Export { name } => print!("{}", api.text(&format!("/keys/{name}")).await?),
            _ => bail!("this key command is only available on the server itself"),
        },
        Command::Token { command } => match command {
            TokenCommand::Create { name, role, repositories, expires } => {
                let mut body = json!({"name": name, "role": role});
                if !repositories.is_empty() {
                    body["repositories"] = json!(repositories);
                }
                if let Some(e) = expires {
                    body["expires_in"] = json!(e);
                }
                let v = api.post("/tokens", body).await?;
                if out.json {
                    print_json(&v);
                } else {
                    println!("{}", v["token"].as_str().unwrap_or_default());
                    eprintln!("Store this token now; it cannot be shown again.");
                }
            }
            TokenCommand::List => crate::commands::print_tokens(&api.get("/tokens").await?, out),
            TokenCommand::Delete { name, id } => {
                let id = match (name, id) {
                    (_, Some(id)) => id,
                    (Some(name), None) => api
                        .get("/tokens")
                        .await?
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|t| t["kind"] == "service" && t["name"] == name.as_str())
                        .and_then(|t| t["id"].as_i64())
                        .ok_or_else(|| anyhow!("no service token {name}"))?,
                    (None, None) => bail!("give a token name or --id"),
                };
                api.delete(&format!("/tokens/{id}")).await?;
                println!("token deleted");
            }
        },
        Command::ContentUser { command } => match command {
            ContentUserCommand::Set { name } => {
                let pw = read_secret("Password", 8)?;
                api.send(api.req(Method::PUT, &format!("/content-users/{name}")).json(&json!({"password": pw})))
                    .await?;
                println!("content user {name} saved");
            }
            ContentUserCommand::List => {
                let v = api.get("/content-users").await?;
                if out.json {
                    print_json(&v);
                } else {
                    for u in v.as_array().into_iter().flatten() {
                        println!("{}", u.as_str().unwrap_or_default());
                    }
                }
            }
            ContentUserCommand::Delete { name } => {
                api.delete(&format!("/content-users/{name}")).await?;
                println!("deleted content user {name}");
            }
        },
        Command::Session { command } => match command {
            SessionCommand::List => crate::commands::print_sessions(&api.get("/sessions").await?, out),
            SessionCommand::End { principal } => {
                let q: String = url_escape(&principal);
                let r = api.send(api.req(Method::DELETE, &format!("/sessions?principal={q}"))).await?;
                let v: Value = r.json().await.unwrap_or_default();
                println!("{principal}: {} sessions ended, {} personal tokens revoked", v["sessions"], v["tokens"]);
            }
        },
        other => bail!("`{}` is not available with --server; run it on the server", command_name(&other)),
    }
    Ok(ExitCode::SUCCESS)
}

async fn wait_job(api: &Api, what: &str, id: i64, out: &Output) -> Result<ExitCode> {
    eprintln!("{what}: queued job #{id}");
    let j = api.follow(id, out.json).await?;
    if out.json {
        print_json(&j);
    } else {
        print_job_result(what, &j);
    }
    Ok(if job_ok(&j) { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn command_name(c: &Command) -> String {
    format!("{c:?}").split([' ', '(', '{']).next().unwrap_or("command").to_lowercase()
}

fn url_escape(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleartext_detection() {
        assert!(cleartext_remote("http://rustyrepo.example.com:8081"));
        assert!(!cleartext_remote("https://rustyrepo.example.com"));
        assert!(!cleartext_remote("http://127.0.0.1:8081"));
        assert!(!cleartext_remote("http://localhost:8081/"));
        assert!(!cleartext_remote("http://[::1]:8081"));
    }
}
