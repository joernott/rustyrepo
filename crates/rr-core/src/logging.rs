//! Logging setup: application log to stdout (text or JSON) plus per-job log
//! files.
//!
//! Any event emitted inside a span that carries a `job_id` field is also
//! appended to `<job_logs>/<job_id>.log` and broadcast to live subscribers
//! (used for Server-Sent Events in the UI).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id};
use tracing::{Event, Subscriber};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;

use crate::config::LogFormat;

/// Shared handle to per-job log files and live subscribers.
#[derive(Clone)]
pub struct JobLogs {
    inner: Arc<Inner>,
}

struct Inner {
    dir: PathBuf,
    files: Mutex<HashMap<i64, File>>,
    live: Mutex<HashMap<i64, broadcast::Sender<String>>>,
}

impl JobLogs {
    pub fn new(dir: &Path) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir: dir.to_path_buf(),
                files: Mutex::new(HashMap::new()),
                live: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn path(&self, job_id: i64) -> PathBuf {
        self.inner.dir.join(format!("{job_id}.log"))
    }

    /// Appends one line to the job log.
    pub fn append(&self, job_id: i64, line: &str) {
        {
            let mut files = self.inner.files.lock().unwrap_or_else(|e| e.into_inner());
            let file = match files.entry(job_id) {
                std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                std::collections::hash_map::Entry::Vacant(v) => {
                    let _ = std::fs::create_dir_all(&self.inner.dir);
                    match OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(self.inner.dir.join(format!("{job_id}.log")))
                    {
                        Ok(f) => v.insert(f),
                        Err(e) => {
                            eprintln!("cannot open job log {job_id}: {e}");
                            return;
                        }
                    }
                }
            };
            let _ = writeln!(file, "{line}");
        }
        let live = self.inner.live.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = live.get(&job_id) {
            let _ = tx.send(line.to_string());
        }
    }

    /// Subscribes to new lines of a running job.
    pub fn subscribe(&self, job_id: i64) -> broadcast::Receiver<String> {
        let mut live = self.inner.live.lock().unwrap_or_else(|e| e.into_inner());
        live.entry(job_id).or_insert_with(|| broadcast::channel(1024).0).subscribe()
    }

    /// Closes the file handle and ends live subscriptions of a finished job.
    pub fn close(&self, job_id: i64) {
        if let Some(f) = self.inner.files.lock().unwrap_or_else(|e| e.into_inner()).remove(&job_id) {
            let _ = f.sync_all();
        }
        self.inner.live.lock().unwrap_or_else(|e| e.into_inner()).remove(&job_id);
    }

    pub fn layer(&self) -> JobLogLayer {
        JobLogLayer { logs: self.clone() }
    }
}

/// `tracing` layer that routes events of job spans to [`JobLogs`].
pub struct JobLogLayer {
    logs: JobLogs,
}

struct JobId(i64);

#[derive(Default)]
struct JobIdVisitor(Option<i64>);

impl Visit for JobIdVisitor {
    fn record_i64(&mut self, field: &Field, value: i64) {
        if field.name() == "job_id" {
            self.0 = Some(value);
        }
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "job_id" {
            self.0 = i64::try_from(value).ok();
        }
    }
    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

#[derive(Default)]
struct LineVisitor {
    message: String,
    fields: String,
}

impl Visit for LineVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            let _ = write!(self.fields, " {}={:?}", field.name(), value);
        }
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            let _ = write!(self.fields, " {}={:?}", field.name(), value);
        }
    }
}

impl<S> Layer<S> for JobLogLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let mut v = JobIdVisitor::default();
        attrs.record(&mut v);
        if let (Some(job), Some(span)) = (v.0, ctx.span(id)) {
            span.extensions_mut().insert(JobId(job));
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let Some(scope) = ctx.event_scope(event) else { return };
        let mut job = None;
        for span in scope.from_root() {
            if let Some(JobId(j)) = span.extensions().get::<JobId>() {
                job = Some(*j);
            }
        }
        let Some(job) = job else { return };
        let mut v = LineVisitor::default();
        event.record(&mut v);
        let line =
            format!("{} {:>5} {}{}", crate::time::now_millis_string(), event.metadata().level(), v.message, v.fields);
        self.logs.append(job, &line);
    }
}

/// Installs the global subscriber. `job_logs` is optional so that offline CLI
/// commands can log to the terminal only.
pub fn init(format: LogFormat, level: &str, job_logs: Option<&JobLogs>) {
    let filter = EnvFilter::try_from_env("RUSTYREPO_LOG").unwrap_or_else(|_| EnvFilter::new(level));
    let job_layer = job_logs.map(JobLogs::layer);
    let registry = tracing_subscriber::registry().with(filter).with(job_layer);
    let res = match format {
        LogFormat::Text => {
            registry.with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr).with_target(false)).try_init()
        }
        LogFormat::Json => {
            registry.with(tracing_subscriber::fmt::layer().json().with_writer(std::io::stderr)).try_init()
        }
    };
    if let Err(e) = res {
        eprintln!("logging already initialised: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_job_events() {
        let dir = tempfile::tempdir().unwrap();
        let logs = JobLogs::new(dir.path());
        let mut rx = logs.subscribe(7);
        let sub = tracing_subscriber::registry().with(logs.layer());
        tracing::subscriber::with_default(sub, || {
            tracing::info!("outside any job");
            let span = tracing::info_span!("sync", job_id = 7i64, repo = "x");
            let _g = span.enter();
            let inner = tracing::info_span!("download");
            let _g2 = inner.enter();
            tracing::warn!(file = "a.rpm", "checksum mismatch");
        });
        logs.close(7);
        let text = std::fs::read_to_string(logs.path(7)).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("WARN checksum mismatch file=\"a.rpm\""), "{text}");
        assert!(rx.try_recv().unwrap().contains("checksum mismatch"));
    }
}
