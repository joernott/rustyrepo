//! Remote mode: the CLI talks to a running daemon through the REST API
//! (`--server URL` or `RUSTYREPO_SERVER`, token in `RUSTYREPO_TOKEN`).

use std::process::ExitCode;

use anyhow::{Context as _, Result, anyhow, bail};
use futures_util::StreamExt;
use reqwest::{Method, StatusCode};
use rr_core::time::to_rfc3339;
use serde_json::{Value, json};

use crate::cli::{Command, JobCommand, KeyCommand, PublicationCommand, RemoteCommand, RepoCommand, SnapshotCommand};
use crate::commands::{Output, table};

pub struct Api {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl Api {
    pub fn new(server: &str, token: Option<String>) -> Result<Self> {
        rr_fetch::http::init_crypto();
        let token = token
            .ok_or_else(|| anyhow!("--server needs a token: set RUSTYREPO_TOKEN (see `rustyrepo token create`)"))?;
        let http =
            reqwest::Client::builder().user_agent(concat!("rustyrepo-cli/", env!("CARGO_PKG_VERSION"))).build()?;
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
            bail!("{status}: {msg} (check RUSTYREPO_TOKEN)");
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
    match state {
        "succeeded" | "warning" => {
            let s = &j["stats"];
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
        Command::Gc(_) => {
            let r = api.post("/maintenance/gc", json!({})).await?;
            return wait_job(api, "gc", r["job"].as_i64().unwrap_or_default(), out).await;
        }
        Command::Verify => {
            let r = api.post("/maintenance/verify", json!({})).await?;
            return wait_job(api, "verify", r["job"].as_i64().unwrap_or_default(), out).await;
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
                                j["repository_id"].as_i64().map(|r| format!("#{r}")).unwrap_or("-".into()),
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
            let text = std::fs::read_to_string(&a.file).with_context(|| format!("reading {}", a.file.display()))?;
            let r = api
                .send(
                    api.req(Method::POST, &format!("/apply?dry_run={}", a.dry_run))
                        .header("content-type", "application/toml")
                        .body(text),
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
        Command::Export => print!("{}", api.text("/export").await?),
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
        },
        Command::Key { command } => match command {
            KeyCommand::List => print_json(&api.get("/keys").await?),
            KeyCommand::Export { name } => print!("{}", api.text(&format!("/keys/{name}")).await?),
            _ => bail!("this key command is only available on the server itself"),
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
