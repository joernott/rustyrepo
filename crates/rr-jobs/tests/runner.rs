use std::sync::Arc;
use std::time::Duration;

use rr_core::config::Config;
use rr_core::logging::JobLogs;
use rr_core::model::ApplyFile;
use rr_core::secrets::MasterKey;
use rr_db::JobState;
use rr_jobs::{JobRunner, JobSpec};
use rr_sync::Context;
use rr_testkit::fixture;
use rr_testkit::http::{Fault, Rule, TestServer};

async fn setup(url: &str) -> (tempfile::TempDir, JobRunner) {
    setup_with(url, |_| {}).await
}

async fn setup_with(url: &str, tweak: impl FnOnce(&mut Config)) -> (tempfile::TempDir, JobRunner) {
    let dir = tempfile::tempdir().unwrap();
    let mut config =
        Config { data_dir: dir.path().join("data"), master_key: dir.path().join("master.key"), ..Default::default() };
    config.sync.max_parallel_jobs = 2;
    tweak(&mut config);
    MasterKey::load_or_create(&config.master_key).unwrap();
    let ctx = Context::open(config).await.unwrap();
    let mut toml = String::new();
    for name in ["a", "b", "c"] {
        toml.push_str(&format!(
            "[[remote]]\nname = \"{name}\"\ntype = \"rpm\"\nurl = \"{url}\"\nretries = 0\n\n\
             [[repository]]\nname = \"{name}\"\nremotes = [\"{name}\"]\n\
             publications = [{{ path = \"{name}\", follow = \"latest\" }}]\n\n"
        ));
    }
    rr_sync::apply::apply(&ctx, &ApplyFile::parse(&toml).unwrap(), false).await.unwrap();
    let logs = JobLogs::new(&ctx.paths.job_logs);
    let _ = rr_core::logging::init(
        rr_core::config::LogFormat::Text,
        "info",
        &rr_core::logging::LogTarget::Stderr,
        Some(&logs),
    );
    (dir, JobRunner::new(Arc::new(ctx), logs))
}

async fn wait_state(r: &JobRunner, id: i64, done: impl Fn(JobState) -> bool) -> rr_db::JobRow {
    for _ in 0..400 {
        let j = r.context().db.job(id).await.unwrap();
        if done(j.state) {
            return j;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("job {id} did not reach the expected state");
}

fn finished(s: JobState) -> bool {
    !matches!(s, JobState::Queued | JobState::Running)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_parallelism_and_cancel() {
    let srv = TestServer::start(fixture("rpm/v1")).await;
    // Package downloads are slow, so jobs overlap.
    srv.add_rule(Rule::new("Packages/*", Fault::Delay(Duration::from_millis(400))));
    let (_dir, r) = setup(&srv.url()).await;
    let a = r.submit(JobSpec::Sync { force: false }, Some("a"), "test").await.unwrap();
    // A second sync of a queued repository is merged into the first.
    assert_eq!(r.submit(JobSpec::Sync { force: false }, Some("a"), "test").await.unwrap(), a);
    let b = r.submit(JobSpec::Sync { force: false }, Some("b"), "test").await.unwrap();
    let c = r.submit(JobSpec::Sync { force: false }, Some("c"), "test").await.unwrap();
    assert!(r.submit(JobSpec::Gc { dry_run: false }, Some("a"), "test").await.is_err());
    assert!(r.submit(JobSpec::Sync { force: false }, None, "test").await.is_err());
    let task = tokio::spawn({
        let r = r.clone();
        async move { r.run().await }
    });

    wait_state(&r, a, |s| s == JobState::Running).await;
    wait_state(&r, b, |s| s == JobState::Running).await;
    // At most two at a time.
    assert_eq!(r.context().db.job(c).await.unwrap().state, JobState::Queued);
    assert!(r.cancel(b, "tester").await.unwrap());
    let jb = wait_state(&r, b, finished).await;
    assert_eq!(jb.state, JobState::Cancelled);
    assert!(jb.error.unwrap().contains("cancelled"));
    let ja = wait_state(&r, a, finished).await;
    assert_eq!(ja.state, JobState::Succeeded, "{:?}", ja.error);
    assert_eq!(ja.stats["packages"], 5);
    let jc = wait_state(&r, c, finished).await;
    assert_eq!(jc.state, JobState::Succeeded);
    // The cancelled repository has no snapshot and nothing published.
    let ctx = r.context();
    let rb = ctx.db.repository("b").await.unwrap();
    assert!(ctx.db.latest_snapshot(rb.id).await.unwrap().is_none());
    assert!(!ctx.paths.public.join("b").exists());
    // Job logs were written.
    let log = std::fs::read_to_string(r.logs().path(a)).unwrap();
    assert!(log.contains("snapshot"), "{log}");
    // b can be synced again after the cancellation.
    let b2 = r.submit(JobSpec::Sync { force: false }, Some("b"), "test").await.unwrap();
    assert_eq!(wait_state(&r, b2, finished).await.state, JobState::Succeeded);

    // Global jobs run alone.
    let g = r.submit(JobSpec::Gc { dry_run: false }, None, "test").await.unwrap();
    assert_eq!(wait_state(&r, g, finished).await.state, JobState::Succeeded);
    let v = r.submit(JobSpec::Verify, None, "test").await.unwrap();
    let jv = wait_state(&r, v, finished).await;
    assert_eq!(jv.state, JobState::Succeeded, "{:?}", jv.stats);
    assert!(jv.stats["checked"].as_u64().unwrap() > 5);

    // Cancelling a queued job.
    srv.add_rule(Rule::new("repodata/*", Fault::Delay(Duration::from_millis(500))));
    let a2 = r.submit(JobSpec::Sync { force: true }, Some("a"), "test").await.unwrap();
    let b3 = r.submit(JobSpec::Sync { force: true }, Some("b"), "test").await.unwrap();
    let c2 = r.submit(JobSpec::Sync { force: true }, Some("c"), "test").await.unwrap();
    assert!(r.cancel(c2, "tester").await.unwrap());
    assert_eq!(r.context().db.job(c2).await.unwrap().state, JobState::Cancelled);
    assert!(!r.cancel(c2, "tester").await.unwrap());

    // Shutdown cancels what does not finish within the grace period.
    wait_state(&r, a2, |s| s == JobState::Running).await;
    r.shutdown(Duration::from_millis(50)).await;
    task.await.unwrap();
    let j = r.context().db.job(a2).await.unwrap();
    assert!(matches!(j.state, JobState::Cancelled | JobState::Succeeded), "{j:?}");
    // b3 may not have been started yet; then it stays queued for the next start.
    let j = r.context().db.job(b3).await.unwrap();
    assert!(matches!(j.state, JobState::Cancelled | JobState::Succeeded | JobState::Queued), "{j:?}");
}

#[tokio::test]
async fn recover_marks_interrupted_jobs() {
    let srv = TestServer::start(fixture("rpm/v1")).await;
    let (_dir, r) = setup(&srv.url()).await;
    let ctx = r.context();
    let ra = ctx.db.repository("a").await.unwrap();
    let rb = ctx.db.repository("b").await.unwrap();
    let ja = ctx.db.create_job("sync", Some(ra.id), "test", &serde_json::json!({})).await.unwrap();
    let jb = ctx.db.create_job("sync", Some(rb.id), "test", &serde_json::json!({})).await.unwrap();
    assert!(ctx.db.start_job(ja).await.unwrap());
    assert!(ctx.db.start_job(jb).await.unwrap());
    // b is locked by "another process" (a CLI sync), a is not.
    let _lock = rr_sync::lock::repository(&ctx.paths.root, "b").unwrap();
    assert_eq!(r.recover().await.unwrap(), 1);
    assert_eq!(ctx.db.job(ja).await.unwrap().state, JobState::Failed);
    assert_eq!(ctx.db.job(jb).await.unwrap().state, JobState::Running);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scheduled_maintenance_and_verify_fire() {
    let srv = TestServer::start(fixture("rpm/v1")).await;
    let (_dir, r) = setup_with(&srv.url(), |c| {
        c.scheduler.maintenance = "* * * * *".into();
        c.scheduler.verify = "* * * * *".into();
    })
    .await;
    tokio::spawn({
        let r = r.clone();
        async move { r.run().await }
    });
    let sync = r.submit(JobSpec::Sync { force: false }, Some("a"), "test").await.unwrap();
    assert_eq!(wait_state(&r, sync, finished).await.state, JobState::Succeeded);

    // Lose a referenced blob: verification must report it.
    let db = &r.context().db;
    let lost = db.referenced_blobs().await.unwrap().into_iter().next().unwrap();
    std::fs::remove_file(rr_store::BlobStore::local_path(r.context().store.as_ref(), &lost).unwrap()).unwrap();

    let sched = rr_jobs::Scheduler::new(r.clone()).with_time_zone(jiff::tz::TimeZone::UTC);
    // The first tick only records "now" as the starting point.
    sched.tick().await;
    assert!(db.system_schedule_last_fired("maintenance").await.unwrap().is_some());
    assert!(db.system_schedule_last_fired("verify").await.unwrap().is_some());
    assert_eq!(db.jobs(&rr_db::JobFilter::default()).await.unwrap().len(), 1);

    // Two minutes later both are due.
    let earlier = rr_core::time::now() - 120;
    db.set_system_schedule_last_fired("maintenance", earlier).await.unwrap();
    db.set_system_schedule_last_fired("verify", earlier).await.unwrap();
    sched.tick().await;
    let jobs = db.jobs(&rr_db::JobFilter::default()).await.unwrap();
    let by_kind = |k: &str| jobs.iter().find(|j| j.kind == k).unwrap_or_else(|| panic!("no {k} job")).id;
    let gc = wait_state(&r, by_kind("gc"), finished).await;
    assert_eq!(gc.state, JobState::Succeeded, "{:?}", gc.error);
    assert_eq!(gc.requested_by, "scheduler");
    let verify = wait_state(&r, by_kind("verify"), finished).await;
    assert_eq!(verify.state, JobState::Failed);
    assert_eq!(verify.stats["missing"], serde_json::json!([lost]));
}
