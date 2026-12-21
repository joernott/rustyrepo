//! Prometheus metrics in the text exposition format.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::http::{HeaderMap, StatusCode, header};

#[derive(Default)]
pub struct Metrics {
    content_requests: [AtomicU64; 6], // by status class 1xx..5xx (index 1..5)
    content_bytes: AtomicU64,
    api_requests: AtomicU64,
}

impl Metrics {
    pub fn content_response(&self, status: StatusCode, headers: &HeaderMap, head: bool) {
        let class = (status.as_u16() / 100).min(5) as usize;
        self.content_requests[class].fetch_add(1, Ordering::Relaxed);
        if !head
            && status.is_success()
            && let Some(n) = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
        {
            self.content_bytes.fetch_add(n, Ordering::Relaxed);
        }
    }

    pub fn api_request(&self) {
        self.api_requests.fetch_add(1, Ordering::Relaxed);
    }

    pub async fn render(&self, state: &crate::AppState) -> String {
        let db = &state.runner.context().db;
        let mut out = String::new();
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
        let _ = writeln!(out, "# HELP rustyrepo_info Build information.\n# TYPE rustyrepo_info gauge");
        let _ = writeln!(out, "rustyrepo_info{{version=\"{}\"}} 1", env!("CARGO_PKG_VERSION"));
        let _ = writeln!(
            out,
            "# HELP rustyrepo_uptime_seconds Seconds since the daemon started.\n# TYPE rustyrepo_uptime_seconds gauge"
        );
        let _ = writeln!(out, "rustyrepo_uptime_seconds {}", state.started.elapsed().as_secs());
        let _ = writeln!(out, "# HELP rustyrepo_jobs Jobs in the database by state.\n# TYPE rustyrepo_jobs gauge");
        if let Ok(counts) = db.job_counts().await {
            for (s, n) in counts {
                let _ = writeln!(out, "rustyrepo_jobs{{state=\"{}\"}} {n}", esc(&s));
            }
        }
        let _ = writeln!(
            out,
            "# HELP rustyrepo_jobs_running Jobs running in this daemon.\n# TYPE rustyrepo_jobs_running gauge"
        );
        let _ = writeln!(out, "rustyrepo_jobs_running {}", state.runner.running_jobs().len());
        let _ = writeln!(
            out,
            "# HELP rustyrepo_repository_last_success_timestamp_seconds End of the last successful sync.\n# TYPE rustyrepo_repository_last_success_timestamp_seconds gauge"
        );
        if let Ok(rows) = db.last_successful_syncs().await {
            for (r, t) in rows {
                let _ = writeln!(
                    out,
                    "rustyrepo_repository_last_success_timestamp_seconds{{repository=\"{}\"}} {t}",
                    esc(&r)
                );
            }
        }
        let _ = writeln!(
            out,
            "# HELP rustyrepo_repository_snapshots Number of snapshots.\n# TYPE rustyrepo_repository_snapshots gauge"
        );
        let _ = writeln!(
            out,
            "# HELP rustyrepo_repository_latest_snapshot_timestamp_seconds Creation time of the newest snapshot.\n# TYPE rustyrepo_repository_latest_snapshot_timestamp_seconds gauge"
        );
        if let Ok(rows) = db.snapshot_stats().await {
            for (r, n, t) in rows {
                let _ = writeln!(out, "rustyrepo_repository_snapshots{{repository=\"{}\"}} {n}", esc(&r));
                if t > 0 {
                    let _ = writeln!(
                        out,
                        "rustyrepo_repository_latest_snapshot_timestamp_seconds{{repository=\"{}\"}} {t}",
                        esc(&r)
                    );
                }
            }
        }
        let _ = writeln!(
            out,
            "# HELP rustyrepo_content_requests_total Content requests by status class.\n# TYPE rustyrepo_content_requests_total counter"
        );
        for (i, c) in self.content_requests.iter().enumerate().skip(1) {
            let _ = writeln!(out, "rustyrepo_content_requests_total{{code=\"{i}xx\"}} {}", c.load(Ordering::Relaxed));
        }
        let _ = writeln!(
            out,
            "# HELP rustyrepo_content_bytes_total Bytes served by the content listener.\n# TYPE rustyrepo_content_bytes_total counter"
        );
        let _ = writeln!(out, "rustyrepo_content_bytes_total {}", self.content_bytes.load(Ordering::Relaxed));
        let _ = writeln!(
            out,
            "# HELP rustyrepo_api_requests_total Authenticated API requests.\n# TYPE rustyrepo_api_requests_total counter"
        );
        let _ = writeln!(out, "rustyrepo_api_requests_total {}", self.api_requests.load(Ordering::Relaxed));
        out
    }
}
