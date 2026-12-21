//! Logging setup: the application log (JSON lines or text; to standard
//! output, standard error or a file) plus per-job log files.
//!
//! The daemon can change the level, format and file while it runs
//! ([`LogHandle::apply`]); applying the same settings again reopens the
//! file, which is what log rotation needs.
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
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context, Layer, Layered, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Registry, reload};

use crate::config::{LogConfig, LogFormat};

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

/// Where the application log goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogTarget {
    Stdout,
    Stderr,
    File(PathBuf),
}

enum Sink {
    Stdout,
    Stderr,
    File(File),
}

/// The log output; shared with the subscriber so that it can be switched.
#[derive(Clone)]
pub struct LogWriter(Arc<Mutex<Sink>>);

impl LogWriter {
    fn open(target: &LogTarget) -> std::io::Result<Sink> {
        Ok(match target {
            LogTarget::Stdout => Sink::Stdout,
            LogTarget::Stderr => Sink::Stderr,
            LogTarget::File(p) => Sink::File(OpenOptions::new().create(true).append(true).open(p)?),
        })
    }

    fn set(&self, target: &LogTarget) -> std::io::Result<()> {
        let sink = Self::open(target)?;
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = sink;
        Ok(())
    }
}

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // One event is one `write` call of the formatter; `write_all` under
        // the lock keeps lines of concurrent events apart.
        let mut sink = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *sink {
            Sink::Stdout => std::io::stdout().lock().write_all(buf)?,
            Sink::Stderr => std::io::stderr().lock().write_all(buf)?,
            Sink::File(f) => f.write_all(buf)?,
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        let mut sink = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *sink {
            Sink::Stdout => std::io::stdout().flush(),
            Sink::Stderr => std::io::stderr().flush(),
            Sink::File(f) => f.flush(),
        }
    }
}

impl<'a> MakeWriter<'a> for LogWriter {
    type Writer = LogWriter;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

type Filtered = Layered<reload::Layer<EnvFilter, Registry>, Registry>;
type Base = Layered<Option<JobLogLayer>, Filtered>;
type Output = Box<dyn Layer<Base> + Send + Sync>;

fn output_layer(format: LogFormat, writer: LogWriter, color: bool) -> Output {
    match format {
        LogFormat::Text => {
            tracing_subscriber::fmt::layer().with_writer(writer).with_ansi(color).with_target(false).boxed()
        }
        // One JSON object per line; the event's fields are top-level keys
        // next to `timestamp`, `level`, `target` and `message`, the fields
        // of the enclosing spans (job id, repository) are in `spans`.
        LogFormat::Json => tracing_subscriber::fmt::layer().json().flatten_event(true).with_writer(writer).boxed(),
    }
}

fn level_filter(level: &str) -> Result<EnvFilter, String> {
    match std::env::var("RUSTYREPO_LOG") {
        Ok(v) if !v.is_empty() => EnvFilter::try_new(&v).map_err(|e| format!("RUSTYREPO_LOG: {e}")),
        _ => EnvFilter::try_new(level).map_err(|e| format!("log.level {level:?}: {e}")),
    }
}

/// Changes the log settings of the running process.
#[derive(Clone)]
pub struct LogHandle {
    filter: reload::Handle<EnvFilter, Registry>,
    output: reload::Handle<Output, Base>,
    writer: LogWriter,
}

impl LogHandle {
    /// Applies level, format and target. A file target is (re)opened, also
    /// when it did not change.
    pub fn apply(&self, format: LogFormat, level: &str, target: &LogTarget) -> Result<(), String> {
        let filter = level_filter(level)?;
        self.writer.set(target).map_err(|e| match target {
            LogTarget::File(p) => format!("log file {}: {e}", p.display()),
            _ => e.to_string(),
        })?;
        let color = terminal(target);
        self.output.reload(output_layer(format, self.writer.clone(), color)).map_err(|e| e.to_string())?;
        self.filter.reload(filter).map_err(|e| e.to_string())
    }
}

fn terminal(target: &LogTarget) -> bool {
    use std::io::IsTerminal;
    match target {
        LogTarget::Stdout => std::io::stdout().is_terminal(),
        LogTarget::Stderr => std::io::stderr().is_terminal(),
        LogTarget::File(_) => false,
    }
}

/// The daemon's log target: the configured file, else standard output.
pub fn daemon_target(cfg: &LogConfig) -> LogTarget {
    cfg.file.clone().map_or(LogTarget::Stdout, LogTarget::File)
}

/// Installs the global subscriber. `job_logs` is optional so that offline CLI
/// commands can log to the terminal only.
pub fn init(
    format: LogFormat,
    level: &str,
    target: &LogTarget,
    job_logs: Option<&JobLogs>,
) -> Result<LogHandle, String> {
    let (filter, filter_handle) = reload::Layer::new(level_filter(level)?);
    let writer = LogWriter(Arc::new(Mutex::new(LogWriter::open(target).map_err(|e| match target {
        LogTarget::File(p) => format!("log file {}: {e}", p.display()),
        _ => e.to_string(),
    })?)));
    let (output, output_handle) = reload::Layer::new(output_layer(format, writer.clone(), terminal(target)));
    let job_layer = job_logs.map(JobLogs::layer);
    tracing_subscriber::registry()
        .with(filter)
        .with(job_layer)
        .with(output)
        .try_init()
        .map_err(|e| format!("logging already initialised: {e}"))?;
    Ok(LogHandle { filter: filter_handle, output: output_handle, writer })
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

    /// The same stack as [`init`], as a scoped subscriber.
    fn stack(format: LogFormat, level: &str, target: &LogTarget) -> (impl Subscriber + Send + Sync, LogHandle) {
        let (filter, filter_handle) = reload::Layer::new(EnvFilter::new(level));
        let writer = LogWriter(Arc::new(Mutex::new(LogWriter::open(target).unwrap())));
        let (output, output_handle) = reload::Layer::new(output_layer(format, writer.clone(), false));
        let sub = tracing_subscriber::registry().with(filter).with(None::<JobLogLayer>).with(output);
        (sub, LogHandle { filter: filter_handle, output: output_handle, writer })
    }

    #[test]
    fn json_lines_to_a_file_and_reconfiguration() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rustyrepo.log");
        let target = LogTarget::File(file.clone());
        let (sub, handle) = stack(LogFormat::Json, "info", &target);
        tracing::subscriber::with_default(sub, || {
            let span = tracing::info_span!("sync", job_id = 7i64, repo = "epel9");
            let _g = span.enter();
            tracing::info!(files = 3, "first line\nsecond line");
            tracing::debug!("filtered out");

            // Rotation: the file is moved away, the same settings reopen it.
            std::fs::rename(&file, dir.path().join("rustyrepo.log.1")).unwrap();
            handle.apply(LogFormat::Json, "debug", &target).unwrap();
            tracing::debug!("after rotation");

            handle.apply(LogFormat::Text, "info", &target).unwrap();
            tracing::warn!(path = "/x", "as text");
            assert!(handle.apply(LogFormat::Text, "no=such=level", &target).is_err());
            assert!(
                handle.apply(LogFormat::Text, "info", &LogTarget::File(dir.path().join("no/such/dir/x.log"))).is_err()
            );
            tracing::warn!("still written after failed changes");
        });

        let old = std::fs::read_to_string(dir.path().join("rustyrepo.log.1")).unwrap();
        assert_eq!(old.lines().count(), 1, "one event is one line: {old}");
        let v: serde_json::Value = serde_json::from_str(old.trim()).unwrap();
        assert_eq!(v["level"], "INFO");
        assert_eq!(v["message"], "first line\nsecond line");
        assert_eq!(v["files"], 3);
        assert_eq!(v["spans"][0]["job_id"], 7);
        assert_eq!(v["spans"][0]["repo"], "epel9");
        assert!(v["timestamp"].as_str().unwrap().ends_with('Z'));

        let new = std::fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = new.lines().collect();
        assert_eq!(lines.len(), 3, "{new}");
        assert_eq!(serde_json::from_str::<serde_json::Value>(lines[0]).unwrap()["message"], "after rotation");
        assert!(lines[1].contains("WARN") && lines[1].contains("as text") && !lines[1].starts_with('{'), "{new}");
        assert!(lines[2].contains("still written"), "{new}");
    }
}
