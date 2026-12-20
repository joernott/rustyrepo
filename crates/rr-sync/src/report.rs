use serde::{Deserialize, Serialize};

/// Result of one repository sync, stored as job statistics and snapshot summary.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SyncReport {
    pub repository: String,
    /// False when upstream had not changed.
    pub changed: bool,
    pub snapshot_id: Option<i64>,
    pub packages: u64,
    pub files: u64,
    pub total_bytes: u64,
    /// Files transferred in this run.
    pub downloaded_files: u64,
    pub downloaded_bytes: u64,
    /// Files that were already in the pool.
    pub reused_files: u64,
    pub retries: u64,
    /// Packages listed upstream but not accessible (strategy prune).
    pub skipped: Vec<SkippedPackage>,
    pub warnings: Vec<String>,
    pub signature: Option<String>,
    pub published: Vec<String>,
    pub duration_secs: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkippedPackage {
    pub path: String,
    pub reason: String,
    /// Skipped from the skip list without asking upstream again.
    pub cached: bool,
}

impl SyncReport {
    pub fn summary_line(&self) -> String {
        if !self.changed {
            return format!("{}: upstream unchanged", self.repository);
        }
        let mut s = format!(
            "{}: snapshot #{} with {} packages ({} files, {}), downloaded {} files ({}), reused {}",
            self.repository,
            self.snapshot_id.unwrap_or_default(),
            self.packages,
            self.files,
            human_bytes(self.total_bytes),
            self.downloaded_files,
            human_bytes(self.downloaded_bytes),
            self.reused_files,
        );
        if !self.skipped.is_empty() {
            s.push_str(&format!(", skipped {} inaccessible", self.skipped.len()));
        }
        s
    }
}

pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[u]) }
}
