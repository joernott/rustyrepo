//! Scheduler: queues syncs according to each repository's `schedule`, runs
//! maintenance (`scheduler.maintenance`) and checks release monitors.
//!
//! For every repository the time of the last scheduled run is stored. A run
//! is due when the next cron time after it has passed (plus the
//! repository's jitter offset). If the daemon was down at that time,
//! `missed_runs = "run-once"` runs it once on start, `"skip"` waits for
//! the next time. A repository seen for the first time starts counting now.

use std::hash::{Hash, Hasher};
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rr_core::config::MissedRuns;
use tracing::{debug, error, info, warn};

use crate::cron::Cron;
use crate::runner::{JobRunner, JobSpec};

/// What a schedule starts.
enum Target {
    Repository {
        id: i64,
        name: String,
    },
    /// Garbage collection and job log retention.
    Maintenance,
    /// Pool verification.
    Verify,
    /// A release monitor's check.
    Monitor(String),
}

impl Target {
    fn describe(&self) -> String {
        match self {
            Self::Repository { name, .. } => format!("repository {name}"),
            Self::Maintenance => "maintenance".into(),
            Self::Verify => "pool verification".into(),
            Self::Monitor(name) => format!("monitor {name}"),
        }
    }

    async fn last_fired(&self, db: &rr_db::Db) -> rr_db::Result<Option<i64>> {
        match self {
            Self::Repository { id, .. } => db.schedule_last_fired(*id).await,
            Self::Maintenance => db.system_schedule_last_fired("maintenance").await,
            Self::Verify => db.system_schedule_last_fired("verify").await,
            Self::Monitor(name) => db.system_schedule_last_fired(&format!("monitor:{name}")).await,
        }
    }

    async fn set_last_fired(&self, db: &rr_db::Db, at: i64) {
        let r = match self {
            Self::Repository { id, .. } => db.set_schedule_last_fired(*id, at).await,
            Self::Maintenance => db.set_system_schedule_last_fired("maintenance", at).await,
            Self::Verify => db.set_system_schedule_last_fired("verify", at).await,
            Self::Monitor(name) => db.set_system_schedule_last_fired(&format!("monitor:{name}"), at).await,
        };
        if let Err(e) = r {
            error!("{}: cannot store schedule state: {e}", self.describe());
        }
    }
}
/// A due run older than this counts as missed.
const MISSED_AFTER: i64 = 5 * 60;

pub struct Scheduler {
    runner: JobRunner,
    tz: TimeZone,
}

/// Stable per-name offset in `0..jitter`.
pub fn jitter_offset(name: &str, jitter: Duration) -> i64 {
    if jitter.is_zero() {
        return 0;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut h);
    (h.finish() % jitter.as_secs().max(1)) as i64
}

/// Decision for one schedule at `now`.
#[derive(Debug, PartialEq, Eq)]
pub enum Due {
    /// Not due; next check at this time.
    Wait(i64),
    Run,
    /// Missed and skipped (record as fired without running).
    Skip,
}

pub fn decide(cron: &Cron, tz: &TimeZone, last: i64, offset: i64, now: i64, missed: MissedRuns) -> Due {
    let Ok(last_ts) = Timestamp::from_second(last) else { return Due::Wait(now + 3600) };
    let Some(next) = cron.next_after(last_ts, tz) else { return Due::Wait(now + 86_400) };
    let at = next.as_second() + offset;
    if at > now {
        return Due::Wait(at);
    }
    if now - at > MISSED_AFTER && missed == MissedRuns::Skip { Due::Skip } else { Due::Run }
}

impl Scheduler {
    pub fn new(runner: JobRunner) -> Self {
        Self { runner, tz: TimeZone::system() }
    }

    pub fn with_time_zone(mut self, tz: TimeZone) -> Self {
        self.tz = tz;
        self
    }

    /// Checks all schedules once; returns the time of the next check.
    pub async fn tick(&self) -> i64 {
        let ctx = self.runner.context().clone();
        let config = ctx.config();
        let cfg = &config.scheduler;
        let jitter = rr_core::time::parse_duration(&cfg.jitter).unwrap_or_default();
        let now = rr_core::time::now();
        let mut next_check = now + 60;
        let repos = match ctx.db.repositories().await {
            Ok(r) => r,
            Err(e) => {
                error!("scheduler: {e}");
                return now + 60;
            }
        };
        let mut schedules: Vec<(Target, String)> = Vec::new();
        for r in repos {
            if let Ok(spec) = rr_sync::context::repo_spec(&r)
                && let Some(s) = spec.schedule
            {
                schedules.push((Target::Repository { id: r.id, name: r.name }, s));
            }
        }
        match ctx.db.monitors().await {
            Ok(list) => {
                for m in list {
                    if let Ok(spec) = crate::monitor::spec_of(&m) {
                        schedules.push((Target::Monitor(m.name), spec.schedule().to_string()));
                    }
                }
            }
            Err(e) => error!("scheduler: {e}"),
        }
        if !cfg.maintenance.trim().is_empty() {
            schedules.push((Target::Maintenance, cfg.maintenance.clone()));
        }
        if !cfg.verify.trim().is_empty() {
            schedules.push((Target::Verify, cfg.verify.clone()));
        }
        for (target, expr) in schedules {
            let what = target.describe();
            let cron = match Cron::parse(&expr) {
                Ok(c) => c,
                Err(e) => {
                    warn!("{what}: {e}");
                    continue;
                }
            };
            let last = match target.last_fired(&ctx.db).await {
                Ok(Some(t)) => t,
                Ok(None) => {
                    target.set_last_fired(&ctx.db, now).await;
                    now
                }
                Err(e) => {
                    error!("scheduler: {e}");
                    continue;
                }
            };
            let offset = match &target {
                Target::Repository { name, .. } | Target::Monitor(name) => jitter_offset(name, jitter),
                _ => 0,
            };
            match decide(&cron, &self.tz, last, offset, now, cfg.missed_runs) {
                Due::Wait(at) => next_check = next_check.min(at),
                Due::Skip => {
                    info!("{what}: scheduled run was missed; waiting for the next one");
                    target.set_last_fired(&ctx.db, now).await;
                }
                Due::Run => {
                    if let Target::Monitor(name) = &target {
                        // A few HTTP requests: in a task of its own, not a job.
                        let (runner, name) = (self.runner.clone(), name.clone());
                        tokio::spawn(async move {
                            if let Err(e) = crate::monitor::check(&runner, &name).await {
                                warn!("monitor {name}: {e}");
                            }
                        });
                        target.set_last_fired(&ctx.db, now).await;
                        continue;
                    }
                    let res = match &target {
                        Target::Maintenance => {
                            self.runner.submit(JobSpec::Gc { dry_run: false }, None, "scheduler").await
                        }
                        Target::Verify => self.runner.submit(JobSpec::Verify, None, "scheduler").await,
                        Target::Repository { name, .. } => {
                            self.runner.submit(JobSpec::Sync { force: false }, Some(name), "scheduler").await
                        }
                        Target::Monitor(_) => unreachable!("started above"),
                    };
                    match res {
                        Ok(job) => debug!(job_id = job, "{what}: scheduled run queued"),
                        Err(e) => error!("{what}: cannot queue scheduled run: {e}"),
                    }
                    target.set_last_fired(&ctx.db, now).await;
                }
            }
        }
        next_check
    }

    /// Runs until `stop` is cancelled. Schedule changes are picked up within
    /// a minute.
    pub async fn run(&self, stop: tokio_util::sync::CancellationToken) {
        info!(time_zone = self.tz.iana_name().unwrap_or("system"), "scheduler started");
        loop {
            let next = self.tick().await;
            let wait = (next - rr_core::time::now()).clamp(1, 60) as u64;
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                _ = stop.cancelled() => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> i64 {
        s.parse::<Timestamp>().unwrap().as_second()
    }

    #[test]
    fn decisions() {
        let c = Cron::parse("0 3 * * *").unwrap();
        let tz = TimeZone::UTC;
        let last = t("2026-01-01T03:00:10Z");
        assert_eq!(
            decide(&c, &tz, last, 0, t("2026-01-01T12:00:00Z"), MissedRuns::RunOnce),
            Due::Wait(t("2026-01-02T03:00:00Z"))
        );
        assert_eq!(decide(&c, &tz, last, 0, t("2026-01-02T03:00:30Z"), MissedRuns::Skip), Due::Run);
        // Daemon was down for two days: one catch-up run, or skip.
        assert_eq!(decide(&c, &tz, last, 0, t("2026-01-03T10:00:00Z"), MissedRuns::RunOnce), Due::Run);
        assert_eq!(decide(&c, &tz, last, 0, t("2026-01-03T10:00:00Z"), MissedRuns::Skip), Due::Skip);
        // Jitter delays the run.
        assert_eq!(
            decide(&c, &tz, last, 120, t("2026-01-02T03:01:00Z"), MissedRuns::Skip),
            Due::Wait(t("2026-01-02T03:02:00Z"))
        );
    }

    #[test]
    fn jitter_is_stable_and_bounded() {
        let j = Duration::from_secs(600);
        assert_eq!(jitter_offset("a", j), jitter_offset("a", j));
        assert!((0..600).contains(&jitter_offset("b", j)));
        assert_eq!(jitter_offset("a", Duration::ZERO), 0);
    }
}
