//! End-to-end: the `rustyrepo serve` binary, the CLI in remote mode, the
//! scheduler, and crash/restart safety.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rr_testkit::fixture;
use rr_testkit::http::{Fault, Rule, TestServer};
use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_rustyrepo");

struct Env {
    dir: tempfile::TempDir,
    config: PathBuf,
    admin: String,
    content: String,
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (cp, ap) = (free_port(), free_port());
        let config = dir.path().join("rustyrepo.toml");
        std::fs::write(
            &config,
            format!(
                "data_dir = \"{d}/data\"\nmaster_key = \"{d}/master.key\"\n\
                 [content]\nlisten = \"127.0.0.1:{cp}\"\n[admin]\nlisten = \"127.0.0.1:{ap}\"\n\
                 [sync]\nmax_parallel_jobs = 2\n[scheduler]\nmissed_runs = \"run-once\"\n",
                d = dir.path().display()
            ),
        )
        .unwrap();
        Self { dir, config, admin: format!("http://127.0.0.1:{ap}"), content: format!("http://127.0.0.1:{cp}") }
    }

    fn cli(&self, args: &[&str]) -> (bool, String, String) {
        let out =
            Command::new(BIN).arg("-c").arg(&self.config).args(args).env_remove("RUSTYREPO_SERVER").output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn ok(&self, args: &[&str]) -> String {
        let (ok, out, err) = self.cli(args);
        assert!(ok, "rustyrepo {args:?} failed:\n{out}\n{err}");
        out
    }

    fn remote(&self, token: &str, args: &[&str]) -> (bool, String, String) {
        let out = Command::new(BIN)
            .arg("-c")
            .arg(&self.config)
            .args(["--server", &self.admin])
            .args(args)
            .env("RUSTYREPO_TOKEN", token)
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn serve(&self) -> Daemon {
        let log =
            std::fs::File::create(self.dir.path().join(format!("serve-{}.log", Instant::now().elapsed().as_nanos())))
                .unwrap();
        let child = Command::new(BIN)
            .arg("-c")
            .arg(&self.config)
            .arg("serve")
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        let daemon = Daemon(child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if get_ok(&format!("{}/readyz", self.admin)) {
                return daemon;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("daemon did not become ready");
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("data/rustyrepo.db")
    }
}

/// GET via a fresh runtime (the test itself is synchronous).
fn get_ok(url: &str) -> bool {
    rr_fetch::http::init_crypto();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async { reqwest::get(url).await.is_ok_and(|r| r.status().is_success()) })
}

/// A running daemon; killed when dropped (also when the test fails).
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn signal(d: &Daemon, sig: &str) {
    assert!(Command::new("kill").args([sig, &d.0.id().to_string()]).status().unwrap().success());
}

fn wait_exit(d: &mut Daemon, timeout: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(s) = d.0.try_wait().unwrap() {
            return Some(s);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

fn job_json(env: &Env, token: &str, id: i64) -> Value {
    let (_, out, _) = env.remote(token, &["--json", "job", "show", &id.to_string()]);
    serde_json::from_str(&out).unwrap_or(Value::Null)
}

fn wait_state(env: &Env, token: &str, id: i64, want: &[&str]) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let j = job_json(env, token, id);
        if want.contains(&j["state"].as_str().unwrap_or("")) {
            return j;
        }
        assert!(Instant::now() < deadline, "job {id} stuck: {j}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn daemon_end_to_end() {
    rr_fetch::http::init_crypto();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let upstream = rt.block_on(TestServer::start(fixture("rpm/v1")));
    let env = Env::new();
    env.ok(&["init"]);
    env.ok(&["key", "generate", "ours", "--uid", "Test <t@example.invalid>", "--algo", "ed25519"]);
    let repos = env.dir.path().join("repos.toml");
    std::fs::write(
        &repos,
        format!(
            "[[remote]]\nname = \"up\"\ntype = \"rpm\"\nurl = \"{}\"\nretries = 0\n\n\
             [[repository]]\nname = \"el9\"\nremotes = [\"up\"]\nschedule = \"0 3 * * *\"\n\
             publications = [{{ path = \"el9\", follow = \"latest\" }}]\n",
            upstream.url()
        ),
    )
    .unwrap();
    env.ok(&["apply", "-f", repos.to_str().unwrap()]);
    let token = env.ok(&["token", "create", "ci", "--role", "admin"]).trim().to_string();
    assert!(token.starts_with("rr_"));
    // The scheduler "missed" yesterday's 03:00 run: run-once catches up.
    rt.block_on(async {
        let db = rr_db::Db::open(&env.db()).await.unwrap();
        let id = db.repository("el9").await.unwrap().id;
        db.set_schedule_last_fired(id, rr_core::time::now() - 2 * 86_400).await.unwrap();
    });

    let mut daemon = env.serve();
    let deadline = Instant::now() + Duration::from_secs(30);
    let first = loop {
        let (_, out, _) = env.remote(&token, &["--json", "job", "list"]);
        let jobs: Value = serde_json::from_str(&out).unwrap();
        if let Some(j) = jobs.as_array().unwrap().iter().find(|j| j["requested_by"] == "scheduler") {
            break j["id"].as_i64().unwrap();
        }
        assert!(Instant::now() < deadline, "scheduler did not catch up: {jobs}");
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(wait_state(&env, &token, first, &["succeeded", "failed"])["state"], "succeeded");
    let r =
        rt.block_on(async { reqwest::get(format!("{}/el9/repodata/repomd.xml", env.content)).await.unwrap().status() });
    assert_eq!(r, 200);

    // Remote CLI: sync with log following, status, job list, wrong token.
    let (ok, out, err) = env.remote(&token, &["sync", "el9", "--force"]);
    assert!(ok, "{out}{err}");
    assert!(out.contains("el9: job #") && out.contains("succeeded"), "{out}");
    assert!(err.contains("snapshot"), "log is streamed to stderr: {err}");
    let (ok, out, _) = env.remote(&token, &["status"]);
    assert!(ok && out.contains("1 repositories"), "{out}");
    let (ok, _, err) = env.remote("rr_bad", &["status"]);
    assert!(!ok && err.contains("401"), "{err}");
    let (ok, _, err) = env.remote(&token, &["init"]);
    assert!(!ok && err.contains("not available with --server"), "{err}");

    // kill -9 in the middle of a sync: nothing is corrupted, the job is
    // marked failed after the restart, and the next sync works.
    upstream.add_rule(Rule::new("repodata/*", Fault::Delay(Duration::from_secs(3))));
    let (ok, out, _) = env.remote(&token, &["--json", "sync", "el9", "--force", "--no-wait"]);
    assert!(ok);
    let job: Value = serde_json::from_str(&out).unwrap();
    let job = job[0]["job"].as_i64().unwrap();
    wait_state(&env, &token, job, &["running"]);
    std::thread::sleep(Duration::from_millis(500));
    signal(&daemon, "-KILL");
    wait_exit(&mut daemon, Duration::from_secs(5)).expect("killed");
    upstream.clear_rules();
    let mut daemon = env.serve();
    let j = job_json(&env, &token, job);
    assert_eq!(j["state"], "failed", "{j}");
    assert!(j["error"].as_str().unwrap().contains("interrupted"));
    let (ok, out, err) = env.remote(&token, &["verify"]);
    assert!(ok, "pool intact after kill -9: {out}{err}");
    let (ok, out, err) = env.remote(&token, &["sync", "el9", "--force"]);
    assert!(ok && out.contains("succeeded"), "{out}{err}");
    let r =
        rt.block_on(async { reqwest::get(format!("{}/el9/repodata/repomd.xml", env.content)).await.unwrap().status() });
    assert_eq!(r, 200);

    // SIGTERM during a sync: the daemon waits for the job (grace period)
    // and exits cleanly.
    upstream.add_rule(Rule::new("repodata/*", Fault::Delay(Duration::from_millis(500))));
    let (_, out, _) = env.remote(&token, &["--json", "sync", "el9", "--force", "--no-wait"]);
    let job = serde_json::from_str::<Value>(&out).unwrap()[0]["job"].as_i64().unwrap();
    wait_state(&env, &token, job, &["running"]);
    signal(&daemon, "-TERM");
    let status = wait_exit(&mut daemon, Duration::from_secs(30)).expect("daemon exits after SIGTERM");
    assert!(status.success(), "{status:?}");
    let (_, out, _) = env.cli(&["--json", "job", "show", &job.to_string()]);
    let j: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(j["state"], "succeeded", "a short job finishes within the grace period: {j}");
}
