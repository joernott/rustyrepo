//! Connection test for a remote: fetches and verifies the top-level
//! metadata with the remote's credentials, TLS and proxy settings, without
//! creating a snapshot.

use std::time::Instant;

use rr_core::model::Format;
use serde::Serialize;

use crate::{Context, Result};

#[derive(Debug, Clone, Serialize)]
pub struct ProbeReport {
    pub remote: String,
    /// Upstream URL (credentials removed) and mirrors.
    pub transport: String,
    /// What was found, one line each.
    pub details: Vec<String>,
    /// Fingerprint of the key that signed the metadata, if `gpg_keys` are set.
    pub signature: Option<String>,
    pub duration_secs: f64,
}

pub async fn probe_remote(ctx: &Context, name: &str) -> Result<ProbeReport> {
    let started = Instant::now();
    let (_, spec) = ctx.remote_spec(name).await?;
    let transport =
        rr_fetch::build_transport(&spec, &ctx.config().sync, &ctx.paths.staging, ctx.master_key.as_ref()).await?;
    let mut details = Vec::new();
    let signature = match spec.format {
        Format::Rpm => {
            let up = crate::rpm::fetch_upstream(ctx, &transport, &spec).await?;
            details.push(format!(
                "repomd.xml{}: {} metadata files ({}), {}",
                up.repomd.revision.as_deref().map(|r| format!(" revision {r}")).unwrap_or_default(),
                up.repomd.data.len(),
                up.repomd.data.iter().map(|d| d.data_type.as_str()).collect::<Vec<_>>().join(", "),
                if up.asc.is_some() { "signed" } else { "not signed" },
            ));
            up.signature
        }
        Format::Deb => {
            let up = crate::deb::fetch_upstream(ctx, &transport, &spec).await?;
            for s in &up.suites {
                let h = &s.release.header;
                details.push(format!(
                    "{}: {} ({}), components {}, architectures {}",
                    s.suite,
                    h.get("Date").unwrap_or("no date"),
                    if s.inrelease.is_some() {
                        "InRelease"
                    } else if s.release_gpg.is_some() {
                        "Release + Release.gpg"
                    } else {
                        "Release, not signed"
                    },
                    h.get("Components").unwrap_or("-"),
                    h.get("Architectures").unwrap_or("-"),
                ));
            }
            up.signature
        }
    };
    Ok(ProbeReport {
        remote: name.to_string(),
        transport: transport.describe(),
        details,
        signature,
        duration_secs: started.elapsed().as_secs_f64(),
    })
}
