//! Pruning `modules.yaml` (modulemd): artifact lists are reduced to the
//! packages present; module streams that lose all their binary artifacts
//! are dropped. Line-based, so formatting and unknown fields are preserved.

use std::collections::HashSet;

/// `name-epoch:version-release.arch` as modulemd writes artifacts.
pub fn artifact_nevra(name: &str, epoch: &str, version: &str, release: &str, arch: &str) -> String {
    let epoch = if epoch.is_empty() { "0" } else { epoch };
    format!("{name}-{epoch}:{version}-{release}.{arch}")
}

fn indent(l: &str) -> usize {
    l.len() - l.trim_start().len()
}

fn is_source(a: &str) -> bool {
    a.ends_with(".src") || a.ends_with(".nosrc")
}

/// Returns the pruned document stream and the number of streams dropped.
pub fn prune_modules(text: &str, present: &HashSet<String>) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut dropped = 0;
    for doc in split_documents(text) {
        let mut lines = Vec::new();
        let mut had_binary = false;
        let mut kept_binary = false;
        // Indentation of the `rpms:` key while inside artifacts/rpms.
        let mut artifacts_at: Option<usize> = None;
        let mut rpms_at: Option<usize> = None;
        for line in doc.lines() {
            let t = line.trim_start();
            let ind = indent(line);
            if let Some(r) = rpms_at {
                let item = t.strip_prefix("- ");
                if (ind > r || (ind == r && item.is_some())) && !t.is_empty() {
                    if let Some(item) = item {
                        let a = item.trim().trim_matches(|c| c == '"' || c == '\'');
                        if !is_source(a) {
                            had_binary = true;
                            if !present.contains(a) {
                                continue;
                            }
                            kept_binary = true;
                        }
                    }
                    lines.push(line);
                    continue;
                }
                rpms_at = None;
            }
            if let Some(a) = artifacts_at
                && ind <= a
                && !t.is_empty()
            {
                artifacts_at = None;
            }
            if t == "artifacts:" {
                artifacts_at = Some(ind);
            } else if artifacts_at.is_some() && t == "rpms:" {
                rpms_at = Some(ind);
            }
            lines.push(line);
        }
        if had_binary && !kept_binary {
            dropped += 1;
            continue;
        }
        for l in lines {
            out.push_str(l);
            out.push('\n');
        }
    }
    (out, dropped)
}

/// Splits a YAML stream into documents, each starting with its `---` line.
fn split_documents(text: &str) -> Vec<String> {
    let mut docs = Vec::new();
    let mut cur = String::new();
    for line in text.lines() {
        if line.starts_with("---") && !cur.trim().is_empty() && cur.trim() != "---" {
            docs.push(std::mem::take(&mut cur));
        }
        if line.starts_with("...") {
            continue;
        }
        cur.push_str(line);
        cur.push('\n');
    }
    if !cur.trim().is_empty() {
        docs.push(cur);
    }
    docs.into_iter().map(|d| d + "...\n").collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"---
document: modulemd
version: 2
data:
  name: nodejs
  stream: "18"
  artifacts:
    rpms:
    - nodejs-1:18.14.2-2.module+el9.x86_64
    - nodejs-1:18.14.2-2.module+el9.src
    - npm-1:9.5.0-1.module+el9.x86_64
  profiles:
    common:
      rpms:
      - nodejs
...
---
document: modulemd
version: 2
data:
  name: other
  stream: "1"
  artifacts:
    rpms:
      - "other-0:1-1.x86_64"
...
---
document: modulemd-defaults
version: 1
data:
  module: nodejs
  stream: "18"
...
"#;

    #[test]
    fn prunes_artifacts_and_empty_streams() {
        let present: HashSet<String> = [artifact_nevra("nodejs", "1", "18.14.2", "2.module+el9", "x86_64")].into();
        let (out, dropped) = prune_modules(DOC, &present);
        assert_eq!(dropped, 1);
        assert!(out.contains("- nodejs-1:18.14.2-2.module+el9.x86_64"));
        assert!(out.contains(".src"), "source artifacts are kept");
        assert!(!out.contains("npm-1:9.5.0"));
        assert!(!out.contains("name: other"));
        assert!(out.contains("document: modulemd-defaults"));
        assert!(out.contains("      - nodejs\n"), "profiles are untouched");
        assert_eq!(out.matches("---").count(), 2);
    }
}
