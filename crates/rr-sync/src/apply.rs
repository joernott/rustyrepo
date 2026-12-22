//! `rustyrepo apply` and the declarations in the configuration files:
//! signing keys, remotes, repositories and release monitors.

use std::collections::HashMap;

use rr_core::model::{ApplyFile, Auth, Format, RemoteSpec, RepositorySpec, Secret, publication_paths_overlap};
use rr_core::monitor::MonitorSpec;
use serde::Serialize;

use crate::context::repo_spec;
use crate::{Context, Result, SyncError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Create,
    Update,
    Unchanged,
    Delete,
}

#[derive(Debug, Clone, Serialize)]
pub struct Change {
    pub kind: &'static str,
    pub name: String,
    pub action: Action,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ApplyReport {
    pub changes: Vec<Change>,
}

impl ApplyReport {
    fn push(&mut self, kind: &'static str, name: &str, action: Action) {
        self.changes.push(Change { kind, name: name.to_string(), action });
    }
    pub fn changed(&self) -> usize {
        self.changes.iter().filter(|c| c.action != Action::Unchanged).count()
    }
}

/// Keeps the stored (sealed) secret when the plaintext did not change, so an
/// unchanged file is reported as unchanged.
fn reuse_sealed(new: &mut RemoteSpec, old: &RemoteSpec, ctx: &Context) {
    let key = ctx.master_key.as_ref();
    let same = |a: &Secret, b: &Secret| match (a.reveal(key), b.reveal(key)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    };
    match (&mut new.auth, &old.auth) {
        (Some(Auth::Basic { password: Some(n), .. }), Some(Auth::Basic { password: Some(o), .. })) if same(n, o) => {
            *n = o.clone()
        }
        (Some(Auth::Bearer { token: Some(n), .. }), Some(Auth::Bearer { token: Some(o), .. })) if same(n, o) => {
            *n = o.clone()
        }
        _ => {}
    }
}

/// A secret sent back as `<redacted>` (from `export` or the API) means "keep
/// the stored value". Without a stored value it is an error, never stored.
fn keep_redacted(new: &mut RemoteSpec, old: Option<&RemoteSpec>) -> Result<()> {
    let marker = Secret::redacted();
    let old_secret = |want_basic: bool| match old.and_then(|o| o.auth.as_ref()) {
        Some(Auth::Basic { password: Some(p), .. }) if want_basic => Some(p.clone()),
        Some(Auth::Bearer { token: Some(t), .. }) if !want_basic => Some(t.clone()),
        _ => None,
    };
    let (slot, basic) = match &mut new.auth {
        Some(Auth::Basic { password: Some(p), .. }) if *p == marker => (p, true),
        Some(Auth::Bearer { token: Some(t), .. }) if *t == marker => (t, false),
        _ => return Ok(()),
    };
    *slot = old_secret(basic).ok_or_else(|| {
        SyncError::Config(format!("remote {}: the secret is redacted and no stored value exists; give it", new.name))
    })?;
    Ok(())
}

pub async fn apply(ctx: &Context, file: &ApplyFile, dry_run: bool) -> Result<ApplyReport> {
    file.validate().map_err(SyncError::Config)?;
    let mut report = ApplyReport::default();

    // Signing keys first: repositories refer to them.
    let mut new_keys = std::collections::HashSet::new();
    for k in &file.signing_keys {
        let created = crate::keys::ensure(ctx, k, dry_run).await?;
        report.push("signing-key", &k.name, if created { Action::Create } else { Action::Unchanged });
        if created {
            new_keys.insert(k.name.as_str());
        }
    }

    // Remotes
    let existing: HashMap<String, RemoteSpec> = ctx
        .db
        .remotes()
        .await?
        .into_iter()
        .filter_map(|r| serde_json::from_value(r.spec).ok().map(|s: RemoteSpec| (s.name.clone(), s)))
        .collect();
    let mut remote_formats: HashMap<String, Format> = existing.iter().map(|(n, s)| (n.clone(), s.format)).collect();
    let mut remotes_to_store = Vec::new();
    for r in &file.remotes {
        let mut spec = r.clone();
        keep_redacted(&mut spec, existing.get(&r.name))?;
        let has_inline = matches!(
            spec.auth,
            Some(Auth::Basic { password: Some(_), .. }) | Some(Auth::Bearer { token: Some(_), .. })
        );
        if has_inline {
            spec.seal_secrets(ctx.require_master_key()?).map_err(|e| SyncError::Config(e.to_string()))?;
        }
        let action = match existing.get(&spec.name) {
            None => Action::Create,
            Some(old) => {
                reuse_sealed(&mut spec, old, ctx);
                if *old == spec { Action::Unchanged } else { Action::Update }
            }
        };
        remote_formats.insert(spec.name.clone(), spec.format);
        report.push("remote", &spec.name, action);
        if action != Action::Unchanged {
            remotes_to_store.push(spec);
        }
    }

    // Repositories
    let existing_repos: HashMap<String, RepositorySpec> =
        ctx.db.repositories().await?.iter().filter_map(|r| repo_spec(r).ok().map(|s| (s.name.clone(), s))).collect();
    let mut repos_to_store = Vec::new();
    for r in &file.repositories {
        let mut format = r.format;
        for rem in &r.remotes {
            let f = *remote_formats
                .get(rem)
                .ok_or_else(|| SyncError::Config(format!("repository {}: unknown remote {rem}", r.name)))?;
            if format.is_some_and(|x| x != f) {
                return Err(SyncError::Config(format!("repository {}: remotes of different types", r.name)));
            }
            format = Some(f);
        }
        let format = format.expect("validated: type or remotes");
        if let Some(k) = &r.signing_key
            && !new_keys.contains(k.as_str())
            && ctx.db.signing_key(k).await.is_err()
        {
            return Err(SyncError::Config(format!(
                "repository {}: signing key {k} does not exist (create it with `rustyrepo key generate {k}`, \
                 or declare an existing key under signing_keys)",
                r.name
            )));
        }
        let action = match existing_repos.get(&r.name) {
            None => Action::Create,
            Some(old) if old == r => Action::Unchanged,
            Some(_) => Action::Update,
        };
        report.push("repository", &r.name, action);
        repos_to_store.push((r.clone(), format, action));
    }

    // Release monitors: of a repository in the file or the database.
    let existing_monitors: HashMap<String, MonitorSpec> = ctx
        .db
        .monitors()
        .await?
        .into_iter()
        .filter_map(|m| serde_json::from_value(m.spec).ok().map(|s: MonitorSpec| (s.name.clone(), s)))
        .collect();
    let mut monitors_to_store = Vec::new();
    for m in &file.monitors {
        if !existing_repos.contains_key(&m.repository) && !file.repositories.iter().any(|r| r.name == m.repository) {
            return Err(SyncError::Config(format!("monitor {}: unknown repository {}", m.name, m.repository)));
        }
        let mut spec = m.clone();
        let old = existing_monitors.get(&m.name);
        spec.keep_secrets(old, ctx.master_key.as_ref()).map_err(SyncError::Config)?;
        if spec.has_inline_secrets() {
            spec.seal_secrets(ctx.require_master_key()?).map_err(|e| SyncError::Config(e.to_string()))?;
        }
        let action = match old {
            None => Action::Create,
            Some(o) if *o == spec => Action::Unchanged,
            Some(_) => Action::Update,
        };
        report.push("monitor", &spec.name, action);
        if action != Action::Unchanged {
            monitors_to_store.push(spec);
        }
    }

    // Publications must not overlap with those of repositories not in the file.
    let repo_ids: HashMap<i64, String> = ctx.db.repositories().await?.into_iter().map(|r| (r.id, r.name)).collect();
    let in_file: std::collections::HashSet<&str> = file.repositories.iter().map(|r| r.name.as_str()).collect();
    for p in ctx.db.publications(None).await? {
        let owner = repo_ids.get(&p.repository_id).cloned().unwrap_or_default();
        if in_file.contains(owner.as_str()) {
            continue;
        }
        for r in &file.repositories {
            for np in &r.publications {
                if publication_paths_overlap(&np.path, &p.path) {
                    return Err(SyncError::Config(format!(
                        "publication {} of {} overlaps with {} of {owner}",
                        np.path, r.name, p.path
                    )));
                }
            }
        }
    }

    if dry_run {
        return Ok(report);
    }

    for spec in remotes_to_store {
        let v = serde_json::to_value(&spec).map_err(|e| SyncError::Other(e.to_string()))?;
        ctx.db.upsert_remote(&spec.name, spec.format.as_str(), &v).await?;
    }
    for (spec, format, action) in repos_to_store {
        let id = if action == Action::Unchanged {
            ctx.db.repository(&spec.name).await?.id
        } else {
            let v = serde_json::to_value(&spec).map_err(|e| SyncError::Other(e.to_string()))?;
            ctx.db.upsert_repository(&spec.name, format.as_str(), spec.strategy.stored_as(), &v).await?
        };
        let wanted: Vec<&str> = spec.publications.iter().map(|p| p.path.as_str()).collect();
        for p in ctx.db.publications(Some(id)).await? {
            if !wanted.contains(&p.path.as_str()) {
                crate::publish::unpublish(ctx, &p.path).await?;
                report.push("publication", &p.path, Action::Delete);
            }
        }
        for p in &spec.publications {
            ctx.db.upsert_publication(id, &p.path, p.follow.is_some()).await?;
        }
    }
    for spec in monitors_to_store {
        let v = serde_json::to_value(&spec).map_err(|e| SyncError::Other(e.to_string()))?;
        ctx.db.upsert_monitor(&spec.name, &v).await?;
    }
    ctx.db.audit("cli", "apply", None, Some("cli"), &serde_json::to_value(&report).unwrap_or_default()).await?;
    Ok(report)
}

/// Current configuration as an apply file (secrets redacted).
pub async fn export(ctx: &Context) -> Result<ApplyFile> {
    let mut f = ApplyFile::default();
    for r in ctx.db.remotes().await? {
        let s: RemoteSpec = serde_json::from_value(r.spec).map_err(|e| SyncError::Config(e.to_string()))?;
        f.remotes.push(s.redacted());
    }
    for r in ctx.db.repositories().await? {
        f.repositories.push(repo_spec(&r)?);
    }
    for m in ctx.db.monitors().await? {
        let s: MonitorSpec = serde_json::from_value(m.spec).map_err(|e| SyncError::Config(e.to_string()))?;
        f.monitors.push(s.redacted());
    }
    Ok(f)
}
