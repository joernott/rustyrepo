//! REST API `/api/v1` (admin listener). Documented in `openapi.json`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::time::Duration;

use axum::Json;
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use rr_core::model::ApplyFile;
use rr_db::{DbError, JobFilter, JobState};
use rr_jobs::{JobError, JobSpec};
use rr_sync::SyncError;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::AppState;
use crate::auth::{Access, Actor, Principal};
use rr_auth::Role;

/// Every route of the API: (method, path, who may call it). The OpenAPI
/// document must list exactly these (checked by a test), and the
/// authorisation middleware refuses routes missing here.
pub const ROUTES: &[(&str, &str, Access)] = &[
    ("get", "/api/v1/status", VIEWER),
    ("post", "/api/v1/apply", ADMIN),
    ("get", "/api/v1/export", ADMIN),
    ("get", "/api/v1/remotes", VIEWER),
    ("get", "/api/v1/remotes/{name}", VIEWER),
    ("delete", "/api/v1/remotes/{name}", ADMIN),
    ("get", "/api/v1/remotes/{name}/skips", VIEWER),
    ("post", "/api/v1/remotes/{name}/recheck", OPERATOR),
    ("post", "/api/v1/remotes/{name}/test", OPERATOR),
    ("get", "/api/v1/schedule", VIEWER),
    ("get", "/api/v1/monitors", VIEWER),
    ("get", "/api/v1/monitors/{name}", VIEWER),
    ("delete", "/api/v1/monitors/{name}", ADMIN),
    ("post", "/api/v1/monitors/{name}/check", OPERATOR),
    ("post", "/api/v1/monitors/{name}/run", OPERATOR),
    ("post", "/api/v1/attention/ack", OPERATOR),
    ("get", "/api/v1/repositories", VIEWER),
    ("get", "/api/v1/repositories/{name}", VIEWER),
    ("delete", "/api/v1/repositories/{name}", ADMIN),
    ("post", "/api/v1/repositories/{name}/sync", OPERATOR),
    ("get", "/api/v1/repositories/{name}/snapshots", VIEWER),
    ("get", "/api/v1/repositories/{name}/closure", VIEWER),
    ("get", "/api/v1/repositories/{name}/packages", VIEWER),
    ("get", "/api/v1/repositories/{name}/uploads", VIEWER),
    ("post", "/api/v1/repositories/{name}/uploads", OPERATOR),
    ("post", "/api/v1/repositories/{name}/uploads/remove", OPERATOR),
    ("get", "/api/v1/snapshots/{id}", VIEWER),
    ("delete", "/api/v1/snapshots/{id}", ADMIN),
    ("get", "/api/v1/snapshots/{id}/diff", VIEWER),
    ("get", "/api/v1/publications", VIEWER),
    ("put", "/api/v1/publications/{path}", OPERATOR),
    ("delete", "/api/v1/publications/{path}", ADMIN),
    ("get", "/api/v1/jobs", VIEWER),
    ("get", "/api/v1/jobs/{id}", VIEWER),
    ("post", "/api/v1/jobs/{id}/cancel", OPERATOR),
    ("get", "/api/v1/jobs/{id}/log", VIEWER),
    ("get", "/api/v1/jobs/{id}/events", VIEWER),
    ("post", "/api/v1/maintenance/gc", OPERATOR),
    ("post", "/api/v1/maintenance/verify", OPERATOR),
    ("get", "/api/v1/maintenance/usage", OPERATOR),
    ("get", "/api/v1/keys", VIEWER),
    ("post", "/api/v1/keys", ADMIN),
    ("post", "/api/v1/keys/import", ADMIN),
    ("get", "/api/v1/keys/{name}", VIEWER),
    ("delete", "/api/v1/keys/{name}", ADMIN),
    ("get", "/api/v1/audit", ADMIN),
    ("get", "/api/v1/tokens", ADMIN),
    ("post", "/api/v1/tokens", ADMIN),
    ("delete", "/api/v1/tokens/{id}", ADMIN),
    ("get", "/api/v1/content-users", ADMIN),
    ("put", "/api/v1/content-users/{name}", ADMIN),
    ("delete", "/api/v1/content-users/{name}", ADMIN),
    ("get", "/api/v1/sessions", ADMIN),
    ("delete", "/api/v1/sessions", ADMIN),
    ("get", "/api/v1/auth/providers", Access::Public),
    ("post", "/api/v1/auth/login", Access::Public),
    ("post", "/api/v1/auth/logout", Access::Authenticated),
    ("get", "/api/v1/auth/me", Access::Authenticated),
    ("get", "/api/v1/auth/oidc/login", Access::Public),
    ("get", "/api/v1/auth/oidc/callback", Access::Public),
    ("post", "/api/v1/auth/oidc/device", Access::Public),
    ("post", "/api/v1/auth/oidc/device/poll", Access::Public),
    ("get", "/api/v1/auth/tokens", Access::Personal),
    ("post", "/api/v1/auth/tokens", Access::Personal),
    ("delete", "/api/v1/auth/tokens/{id}", Access::Personal),
    ("get", "/api/v1/openapi.json", Access::Public),
];

const VIEWER: Access = Access::Role(Role::Viewer);
const OPERATOR: Access = Access::Role(Role::Operator);
const ADMIN: Access = Access::Role(Role::Admin);

pub const OPENAPI: &str = include_str!("../openapi.json");

pub fn router(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/status", get(status))
        .route("/api/v1/apply", post(apply))
        .route("/api/v1/export", get(export))
        .route("/api/v1/schedule", get(schedule))
        .route("/api/v1/remotes", get(remotes))
        .route("/api/v1/remotes/{name}", get(remote).delete(delete_remote))
        .route("/api/v1/remotes/{name}/skips", get(skips))
        .route("/api/v1/remotes/{name}/recheck", post(recheck))
        .route("/api/v1/remotes/{name}/test", post(test_remote))
        .route("/api/v1/monitors", get(monitors))
        .route("/api/v1/monitors/{name}", get(monitor).delete(delete_monitor))
        .route("/api/v1/monitors/{name}/check", post(check_monitor))
        .route("/api/v1/monitors/{name}/run", post(run_monitor))
        .route("/api/v1/attention/ack", post(ack_attention))
        .route("/api/v1/repositories", get(repositories))
        .route("/api/v1/repositories/{name}", get(repository).delete(delete_repository))
        .route("/api/v1/repositories/{name}/sync", post(sync))
        .route("/api/v1/repositories/{name}/snapshots", get(snapshots))
        .route("/api/v1/repositories/{name}/closure", get(closure))
        .route("/api/v1/repositories/{name}/packages", get(repository_packages))
        .route("/api/v1/repositories/{name}/uploads", get(uploads).post(upload).layer(DefaultBodyLimit::disable()))
        .route("/api/v1/repositories/{name}/uploads/remove", post(remove_uploads))
        .route("/api/v1/snapshots/{id}", get(snapshot).delete(delete_snapshot))
        .route("/api/v1/snapshots/{id}/diff", get(snapshot_diff))
        .route("/api/v1/publications", get(publications))
        .route("/api/v1/publications/{*path}", axum::routing::put(publish).delete(unpublish))
        .route("/api/v1/jobs", get(jobs))
        .route("/api/v1/jobs/{id}", get(job))
        .route("/api/v1/jobs/{id}/cancel", post(cancel_job))
        .route("/api/v1/jobs/{id}/log", get(job_log))
        .route("/api/v1/jobs/{id}/events", get(job_events))
        .route("/api/v1/maintenance/gc", post(gc))
        .route("/api/v1/maintenance/verify", post(verify))
        .route("/api/v1/maintenance/usage", get(usage))
        .route("/api/v1/keys", get(keys).post(create_key))
        .route("/api/v1/keys/import", post(import_key))
        .route("/api/v1/keys/{name}", get(key).delete(delete_key))
        .route("/api/v1/audit", get(audit))
        .route("/api/v1/openapi.json", get(openapi))
        .merge(crate::auth_api::router())
        .route_layer(axum::middleware::from_fn_with_state(state.clone(), crate::auth::authorize))
        .route_layer(axum::middleware::from_fn_with_state(state, count_request))
}

async fn count_request(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    state.metrics.api_request();
    next.run(req).await
}

// ------------------------------------------------------------------ errors

#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String);

impl ApiError {
    pub fn bad(msg: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, msg.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

impl From<DbError> for ApiError {
    fn from(e: DbError) -> Self {
        let code = match &e {
            DbError::NotFound(_) => StatusCode::NOT_FOUND,
            DbError::Conflict(_) => StatusCode::CONFLICT,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self(code, e.to_string())
    }
}

impl From<SyncError> for ApiError {
    fn from(e: SyncError) -> Self {
        match e {
            SyncError::Db(d) => d.into(),
            SyncError::Config(_) | SyncError::Pgp(_) => Self(StatusCode::BAD_REQUEST, e.to_string()),
            SyncError::Locked(_) => Self(StatusCode::CONFLICT, e.to_string()),
            _ => Self(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        }
    }
}

impl From<JobError> for ApiError {
    fn from(e: JobError) -> Self {
        match e {
            JobError::Db(d) => d.into(),
            JobError::Invalid(m) => Self::bad(m),
        }
    }
}

pub(crate) type ApiResult<T = Json<Value>> = Result<T, ApiError>;

pub(crate) fn to_json<T: serde::Serialize>(v: &T) -> Json<Value> {
    Json(serde_json::to_value(v).unwrap_or_default())
}

fn accepted(job: i64) -> (StatusCode, Json<Value>) {
    (StatusCode::ACCEPTED, Json(json!({"job": job})))
}

pub(crate) async fn audit_log(state: &AppState, actor: &Actor, action: &str, target: Option<&str>, details: Value) {
    let _ = state.runner.context().db.audit(&actor.0, action, target, Some("api"), &details).await;
}

// ------------------------------------------------------------------ status

async fn status(State(s): State<AppState>, Extension(p): Extension<Option<Principal>>) -> ApiResult {
    let ctx = s.runner.context();
    let queued = ctx.db.queued_jobs().await?.len();
    let mut v = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_seconds": s.started.elapsed().as_secs(),
        "jobs_running": s.runner.running_jobs(),
        "jobs_queued": queued,
        "repositories": ctx.db.repositories().await?.len(),
    });
    // Tokens limited to some repositories see only the counters.
    if p.as_ref().is_some_and(|p| p.repositories.is_none()) {
        let disk = rr_sync::maint::disk_space(&ctx.paths.root).map(|d| (d.total_bytes, d.free_bytes));
        v["disk"] = disk.map_or(Value::Null, |(total, free)| json!({"total_bytes": total, "free_bytes": free}));
        v["warnings"] = Value::Array(warnings(&s, disk).await?);
    }
    Ok(Json(v))
}

/// Things an operator should look at: failed syncs, newly inaccessible
/// packages, low disk space, recent break-glass logins, new versions found
/// by release monitors. Each has a `key`; an acknowledged key is left out
/// (see [`ack_attention`]).
async fn warnings(s: &AppState, disk: Option<(u64, u64)>) -> Result<Vec<Value>, ApiError> {
    let ctx = s.runner.context();
    let db = &ctx.db;
    let now = rr_core::time::now();
    let mut out = Vec::new();
    if let Some((n, last)) = Some(db.audit_count_since("root.login", now - 86_400).await?).filter(|(n, _)| *n > 0) {
        out.push(json!({
            "kind": "root_login", "key": format!("root_login:{}", last.unwrap_or_default()), "count": n, "last": last,
            "message": format!("{n} break-glass root login(s) in the last 24 hours"),
        }));
    }
    for r in db.repositories().await? {
        let filter = JobFilter { repository_id: Some(r.id), limit: Some(1), ..Default::default() };
        if let Some(j) = db.jobs(&filter).await?.into_iter().next()
            && j.state == JobState::Failed
        {
            let error = j.error.as_deref().unwrap_or("unknown error");
            out.push(json!({
                "kind": "job_failed", "key": format!("job_failed:{}", j.id),
                "repository": r.name, "job": j.id, "job_kind": j.kind, "error": error,
                "message": format!("{} {} failed: {error}", r.name, j.kind),
            }));
        }
    }
    let last_verify = JobFilter { kind: Some("verify".into()), limit: Some(1), ..Default::default() };
    if let Some(j) = db.jobs(&last_verify).await?.into_iter().next()
        && j.state == JobState::Failed
    {
        let n = |k: &str| j.stats[k].as_array().map_or(0, Vec::len);
        let (corrupt, missing) = (n("corrupt"), n("missing"));
        out.push(json!({
            "kind": "verify_failed", "key": format!("verify_failed:{}", j.id),
            "job": j.id, "corrupt": corrupt, "missing": missing,
            "message": format!("pool verification found {corrupt} corrupt and {missing} missing file(s)"),
        }));
    }
    for (remote, n) in db.new_skips_since(now - 7 * 86_400).await? {
        out.push(json!({
            "kind": "newly_inaccessible", "key": format!("newly_inaccessible:{remote}:{n}"), "remote": remote, "count": n,
            "message": format!("{remote}: {n} package(s) became inaccessible in the last 7 days"),
        }));
    }
    if let Some((total, free)) = disk
        && total > 0
        && free.saturating_mul(10) < total
    {
        // Acknowledged for the day.
        out.push(json!({
            "kind": "disk_low", "key": format!("disk_low:{}", now / 86_400), "free_bytes": free, "total_bytes": total,
            "message": format!("only {} free on the data file system", rr_sync::report::human_bytes(free)),
        }));
    }
    for m in db.monitors().await? {
        let Ok(spec) = rr_jobs::monitor::spec_of(&m) else { continue };
        if let (Some(error), Some(since)) = (&m.error, m.failing_since) {
            out.push(json!({
                "kind": "monitor_failed", "key": format!("monitor_failed:{}:{since}", m.name),
                "monitor": m.name, "error": error, "message": format!("monitor {}: {error}", m.name),
            }));
        }
        let st = rr_jobs::monitor::status(ctx, &m).await;
        if st.pending
            && spec.notify
            && let Some(version) = &m.latest_version
        {
            out.push(json!({
                "kind": "monitor", "key": format!("monitor:{}:{version}", m.name),
                "monitor": m.name, "repository": spec.repository, "package": spec.package,
                "version": version, "current": st.current,
                "action": spec.action.as_ref().map(rr_core::monitor::MonitorAction::kind),
                "message": format!("{} {version} is available upstream ({} has {})", spec.package, spec.repository,
                    st.current.as_deref().unwrap_or("none")),
            }));
        }
    }
    let acked = db.acked_attention().await?;
    out.retain(|w| w["key"].as_str().is_none_or(|k| !acked.contains(k)));
    Ok(out)
}

async fn openapi() -> Response {
    ([(header::CONTENT_TYPE, "application/json")], OPENAPI).into_response()
}

// ------------------------------------------------------- configuration

#[derive(Deserialize)]
struct DryRun {
    #[serde(default)]
    dry_run: bool,
}

/// Body: YAML (`application/yaml`), JSON (`application/json`) or TOML (any
/// other content type), as for `rustyrepo apply`.
async fn apply(
    State(s): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<DryRun>,
    headers: HeaderMap,
    body: String,
) -> ApiResult {
    let ctype = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    // JSON is YAML: both take mappings by name or lists of named items.
    let file: ApplyFile = if ctype.starts_with("application/json") || ctype.contains("yaml") {
        rr_core::config_load::load_texts(&[("request.yaml", &body)]).map_err(|e| ApiError::bad(e.to_string()))?.declared
    } else {
        ApplyFile::parse(&body).map_err(ApiError::bad)?
    };
    // Key files are paths on the server: only its own configuration and
    // the local command line may name them.
    if !file.signing_keys.is_empty() {
        return Err(ApiError::bad(
            "signing_keys cannot be applied through the API; use POST /api/v1/keys/import or the server's configuration",
        ));
    }
    let ctx = s.runner.context();
    let report = rr_sync::apply::apply(ctx, &file, q.dry_run).await?;
    let mut out = serde_json::to_value(&report).unwrap_or_default();
    if !q.dry_run {
        audit_log(&s, &actor, "apply", None, json!({"changes": report.changed()})).await;
        s.reload_access().await;
        let touched = |kind: &str| -> Vec<String> {
            report
                .changes
                .iter()
                .filter(|c| c.kind == kind && c.action != rr_sync::apply::Action::Unchanged)
                .map(|c| c.name.clone())
                .collect()
        };
        if let Some(w) = write_back(&s, &touched("remote"), &touched("repository"), &touched("monitor")).await {
            out["config_warning"] = json!(w);
        }
    }
    Ok(Json(out))
}

/// Writes the stored definitions of the named remotes and repositories to
/// the daemon's file in the configuration directory, so that the next
/// reload does not undo what the API just did. Returns a warning when that
/// was not possible (the change itself is in effect).
async fn write_back(s: &AppState, remotes: &[String], repositories: &[String], monitors: &[String]) -> Option<String> {
    let managed = s.managed_config()?;
    if remotes.is_empty() && repositories.is_empty() && monitors.is_empty() {
        return None;
    }
    let result = async {
        let mut set = rr_sync::apply::export(s.runner.context()).await.map_err(|e| e.to_string())?;
        set.remotes.retain(|r| remotes.contains(&r.name));
        set.repositories.retain(|r| repositories.contains(&r.name));
        set.monitors.retain(|m| monitors.contains(&m.name));
        tokio::task::spawn_blocking(move || managed.update(&set, &[]).map_err(|e| e.to_string()))
            .await
            .map_err(|e| e.to_string())?
    }
    .await;
    result.err().map(|e| {
        let w = format!("the change is in effect, but could not be written to the configuration directory: {e}");
        tracing::warn!("{w}");
        w
    })
}

/// Refuses to delete what a configuration file declares (the next reload
/// would create it again); returns the managed file to clean up after.
async fn deletable(s: &AppState, collection: &'static str, name: &str) -> Result<(), ApiError> {
    let Some(managed) = s.managed_config() else { return Ok(()) };
    let n = name.to_string();
    let found = tokio::task::spawn_blocking(move || managed.declared_elsewhere(collection, &n))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match found {
        Some(file) => Err(ApiError(
            StatusCode::CONFLICT,
            format!(
                "{name} is declared in {}; remove it there and run `rustyrepo reload`, then delete it",
                file.display()
            ),
        )),
        None => Ok(()),
    }
}

async fn forget(s: &AppState, collection: &'static str, name: &str) {
    let Some(managed) = s.managed_config() else { return };
    let n = name.to_string();
    let r = tokio::task::spawn_blocking(move || managed.update(&Default::default(), &[(collection, &n)])).await;
    if let Ok(Err(e)) = r {
        tracing::warn!("{name} was deleted, but is still in the configuration directory: {e}");
    }
}

#[derive(Deserialize)]
struct ExportQuery {
    #[serde(default)]
    format: Option<String>,
}

/// Remotes and repositories as a document for `apply`: YAML, or TOML with
/// `?format=toml`.
async fn export(State(s): State<AppState>, Query(q): Query<ExportQuery>) -> ApiResult<Response> {
    let f = rr_sync::apply::export(s.runner.context()).await?;
    let internal = |e: String| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e);
    match q.format.as_deref().unwrap_or("yaml") {
        "yaml" => {
            let text = rr_core::config_load::to_yaml(None, &f).map_err(internal)?;
            Ok(([(header::CONTENT_TYPE, "application/yaml")], text).into_response())
        }
        "toml" => {
            let text = toml::to_string_pretty(&f).map_err(|e| internal(e.to_string()))?;
            Ok(([(header::CONTENT_TYPE, "application/toml")], text).into_response())
        }
        other => Err(ApiError::bad(format!("unknown format {other:?} (yaml, toml)"))),
    }
}

// ------------------------------------------------------------ remotes

async fn remotes(State(s): State<AppState>) -> ApiResult {
    let ctx = s.runner.context();
    let mut out = Vec::new();
    for r in ctx.db.remotes().await? {
        let (_, spec) = ctx.remote_spec(&r.name).await?;
        out.push(spec.redacted());
    }
    Ok(to_json(&out))
}

async fn remote(State(s): State<AppState>, Path(name): Path<String>) -> ApiResult {
    let ctx = s.runner.context();
    let (row, spec) = ctx.remote_spec(&name).await?;
    let skips = ctx.db.skip_entries(row.id).await?.len();
    Ok(Json(json!({"spec": spec.redacted(), "skipped_packages": skips})))
}

async fn delete_remote(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
) -> ApiResult<StatusCode> {
    deletable(&s, "remotes", &name).await?;
    s.runner.context().db.delete_remote(&name).await?;
    forget(&s, "remotes", &name).await;
    audit_log(&s, &a, "remote.delete", Some(&name), json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Connection test: fetches and verifies the top-level metadata.
async fn test_remote(State(s): State<AppState>, Path(name): Path<String>) -> ApiResult {
    let ctx = s.runner.context();
    ctx.db.remote(&name).await?;
    match tokio::time::timeout(Duration::from_secs(120), rr_sync::probe::probe_remote(ctx, &name)).await {
        Ok(Ok(r)) => Ok(Json(json!({"ok": true, "report": r}))),
        Ok(Err(e @ (SyncError::Db(_) | SyncError::Config(_)))) => Err(e.into()),
        Ok(Err(e)) => Ok(Json(json!({"ok": false, "error": e.to_string()}))),
        Err(_) => Ok(Json(json!({"ok": false, "error": "no answer within 2 minutes"}))),
    }
}

async fn skips(State(s): State<AppState>, Path(name): Path<String>) -> ApiResult {
    let db = &s.runner.context().db;
    Ok(to_json(&db.skip_entries(db.remote(&name).await?.id).await?))
}

async fn recheck(State(s): State<AppState>, Extension(a): Extension<Actor>, Path(name): Path<String>) -> ApiResult {
    let db = &s.runner.context().db;
    let n = db.expire_skips(db.remote(&name).await?.id).await?;
    audit_log(&s, &a, "remote.recheck", Some(&name), json!({"expired": n})).await;
    Ok(Json(json!({"expired": n})))
}

// ----------------------------------------------------------- monitors

async fn monitor_json(s: &AppState, m: &rr_db::MonitorRow) -> Result<Value, ApiError> {
    let ctx = s.runner.context();
    let spec = rr_jobs::monitor::spec_of(m).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let st = rr_jobs::monitor::status(ctx, m).await;
    Ok(json!({
        "spec": spec.redacted(),
        "current_version": st.current,
        "pending": st.pending,
        "latest_version": m.latest_version,
        "latest_tag": m.latest_tag,
        "assets": m.assets,
        "checked_at": m.checked_at,
        "error": m.error,
        "failing_since": m.failing_since,
        "handled_version": m.handled_version,
        "handled_at": m.handled_at,
        "handled_by": m.handled_by,
    }))
}

async fn monitors(State(s): State<AppState>) -> ApiResult {
    let mut out = Vec::new();
    for m in s.runner.context().db.monitors().await? {
        out.push(monitor_json(&s, &m).await?);
    }
    Ok(Json(Value::Array(out)))
}

async fn monitor(State(s): State<AppState>, Path(name): Path<String>) -> ApiResult {
    let m = s.runner.context().db.monitor(&name).await?;
    Ok(Json(monitor_json(&s, &m).await?))
}

async fn delete_monitor(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
) -> ApiResult<StatusCode> {
    deletable(&s, "monitors", &name).await?;
    s.runner.context().db.delete_monitor(&name).await?;
    forget(&s, "monitors", &name).await;
    audit_log(&s, &a, "monitor.delete", Some(&name), json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Asks upstream now; returns the monitor as GET does.
async fn check_monitor(State(s): State<AppState>, Path(name): Path<String>) -> ApiResult {
    s.runner.context().db.monitor(&name).await?;
    let m = rr_jobs::monitor::check(&s.runner, &name).await.map_err(|e| ApiError(StatusCode::CONFLICT, e))?;
    Ok(Json(monitor_json(&s, &m).await?))
}

/// Runs the monitor's action for the newest version found.
async fn run_monitor(State(s): State<AppState>, Extension(a): Extension<Actor>, Path(name): Path<String>) -> ApiResult {
    s.runner.context().db.monitor(&name).await?;
    match rr_jobs::monitor::run(&s.runner, &name, &a.0).await {
        Ok(result) => Ok(Json(json!({"ok": true, "result": result}))),
        Err(e) => Ok(Json(json!({"ok": false, "error": e}))),
    }
}

#[derive(Deserialize)]
struct AckBody {
    key: String,
}

/// Removes an entry from "needs attention". For a version a monitor found
/// this means: no action for that version.
async fn ack_attention(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Json(b): Json<AckBody>,
) -> ApiResult<StatusCode> {
    let ctx = s.runner.context();
    if b.key.is_empty() || b.key.len() > 512 {
        return Err(ApiError::bad("invalid key"));
    }
    if let Some(rest) = b.key.strip_prefix("monitor:") {
        let (name, version) = rest.split_once(':').ok_or_else(|| ApiError::bad("invalid key"))?;
        ctx.db.monitor(name).await?;
        rr_jobs::monitor::acknowledge(ctx, name, version, &a.0).await.map_err(|e| ApiError(StatusCode::CONFLICT, e))?;
    } else {
        ctx.db.ack_attention(&b.key, &a.0).await?;
        audit_log(&s, &a, "attention.ack", Some(&b.key), json!({})).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------- repositories

async fn repositories(State(s): State<AppState>) -> ApiResult {
    let db = &s.runner.context().db;
    let mut out = Vec::new();
    for r in db.repositories().await? {
        let latest = db.latest_snapshot(r.id).await?;
        let last_job = db
            .jobs(&JobFilter { repository_id: Some(r.id), limit: Some(1), ..Default::default() })
            .await?
            .into_iter()
            .next();
        out.push(json!({"repository": r, "latest_snapshot": latest, "last_job": last_job}));
    }
    Ok(Json(Value::Array(out)))
}

async fn repository(State(s): State<AppState>, Path(name): Path<String>) -> ApiResult {
    let ctx = s.runner.context();
    let (row, spec) = ctx.repository_spec(&name).await?;
    let pubs = ctx.db.publications(Some(row.id)).await?;
    let latest = ctx.db.latest_snapshot(row.id).await?;
    Ok(Json(json!({"spec": spec, "publications": pubs, "latest_snapshot": latest})))
}

async fn delete_repository(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
) -> ApiResult<StatusCode> {
    deletable(&s, "repositories", &name).await?;
    rr_sync::publish::delete_repository(s.runner.context(), &name).await?;
    forget(&s, "repositories", &name).await;
    audit_log(&s, &a, "repository.delete", Some(&name), json!({})).await;
    s.reload_access().await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
struct SyncBody {
    #[serde(default)]
    force: bool,
}

async fn sync(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
    body: Option<Json<SyncBody>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let force = body.map(|b| b.0.force).unwrap_or(false);
    let job = s.runner.submit(JobSpec::Sync { force }, Some(&name), &a.0).await?;
    Ok(accepted(job))
}

async fn snapshots(State(s): State<AppState>, Path(name): Path<String>) -> ApiResult {
    let db = &s.runner.context().db;
    Ok(to_json(&db.snapshots(db.repository(&name).await?.id).await?))
}

#[derive(Deserialize)]
struct Files {
    #[serde(default)]
    files: bool,
}

async fn snapshot(State(s): State<AppState>, Path(id): Path<i64>, Query(q): Query<Files>) -> ApiResult {
    let db = &s.runner.context().db;
    let snap = db.snapshot(id).await?;
    let files = if q.files { db.snapshot_entries(id).await? } else { Vec::new() };
    Ok(Json(json!({"snapshot": snap, "files": files})))
}

#[derive(Deserialize)]
struct DiffQuery {
    base: Option<i64>,
}

#[derive(Deserialize)]
struct ClosureQuery {
    /// Comma-separated repository names.
    #[serde(default)]
    lookaside: String,
    snapshot: Option<i64>,
    #[serde(default)]
    newest: bool,
}

async fn closure(
    State(s): State<AppState>,
    Extension(p): Extension<Option<Principal>>,
    Path(name): Path<String>,
    Query(q): Query<ClosureQuery>,
) -> ApiResult {
    let lookaside: Vec<String> =
        q.lookaside.split(',').map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
    // A token limited to some repositories may only look at those.
    if let Some(scope) = p.as_ref().and_then(|p| p.repositories.as_ref())
        && let Some(other) = lookaside.iter().find(|l| !scope.contains(l))
    {
        return Err(ApiError(StatusCode::FORBIDDEN, format!("no access to repository {other}")));
    }
    let r = rr_sync::closure::closure(s.runner.context(), &name, q.snapshot, &lookaside, q.newest).await?;
    Ok(to_json(&r))
}

#[derive(Deserialize)]
struct ScheduleQuery {
    cron: String,
    count: Option<usize>,
}

/// Checks a cron expression and tells when it is due next: the check behind
/// the schedule fields of the web UI.
async fn schedule(Query(q): Query<ScheduleQuery>) -> ApiResult {
    let next = rr_jobs::cron::next_runs(&q.cron, q.count.unwrap_or(3).clamp(1, 20)).map_err(ApiError::bad)?;
    Ok(Json(json!({"cron": q.cron.trim(), "next": next.iter().map(ToString::to_string).collect::<Vec<_>>()})))
}

#[derive(Deserialize)]
struct PackagesQuery {
    /// Part of the name, case ignored; empty: all.
    #[serde(default)]
    q: String,
    limit: Option<usize>,
}

/// Package names in the latest snapshot, with their newest version: the
/// search behind the package field of a monitor.
async fn repository_packages(
    State(s): State<AppState>,
    Path(name): Path<String>,
    Query(q): Query<PackagesQuery>,
) -> ApiResult {
    let ctx = s.runner.context();
    ctx.db.repository(&name).await?;
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    let found = rr_jobs::monitor::packages(ctx, &name, q.q.trim(), limit)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(Value::Array(found.into_iter().map(|(name, version)| json!({"name": name, "version": version})).collect())))
}

async fn snapshot_diff(State(s): State<AppState>, Path(id): Path<i64>, Query(q): Query<DiffQuery>) -> ApiResult {
    Ok(to_json(&rr_sync::diff::diff_snapshots(s.runner.context(), id, q.base).await?))
}

async fn delete_snapshot(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let db = &s.runner.context().db;
    if db.publications(None).await?.iter().any(|p| p.snapshot_id == Some(id)) {
        return Err(ApiError(StatusCode::CONFLICT, format!("snapshot #{id} is published")));
    }
    db.delete_snapshot(id).await?;
    audit_log(&s, &a, "snapshot.delete", Some(&format!("#{id}")), json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------ uploads

async fn uploads(State(s): State<AppState>, Path(name): Path<String>) -> ApiResult {
    let db = &s.runner.context().db;
    Ok(to_json(&db.uploads(db.repository(&name).await?.id).await?))
}

#[derive(Deserialize)]
struct UploadQuery {
    #[serde(default)]
    replace: bool,
}

/// Multipart form; every file part is a package. Starts an upload job.
async fn upload(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
    Query(q): Query<UploadQuery>,
    mut form: Multipart,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let ctx = s.runner.context();
    ctx.db.repository(&name).await?;
    let mut rnd = [0u8; 8];
    getrandom::fill(&mut rnd).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let dir = ctx.paths.tmp.join(format!("upload-{}", rnd.iter().map(|b| format!("{b:02x}")).collect::<String>()));
    let io = |e: std::io::Error| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    tokio::fs::create_dir_all(&dir).await.map_err(io)?;
    let mut files = Vec::new();
    let result: ApiResult<()> = async {
        while let Some(mut field) = form.next_field().await.map_err(|e| ApiError::bad(e.to_string()))? {
            let Some(fname) = field.file_name().map(str::to_string) else { continue };
            let base = fname.rsplit(['/', '\\']).next().unwrap_or_default().to_string();
            if base.is_empty() || base.starts_with('.') || !(base.ends_with(".rpm") || base.ends_with(".deb")) {
                return Err(ApiError::bad(format!("{fname:?}: expected a .rpm or .deb file")));
            }
            let path = dir.join(format!("{}-{base}", files.len()));
            let mut f = tokio::fs::File::create(&path).await.map_err(io)?;
            while let Some(chunk) = field.chunk().await.map_err(|e| ApiError::bad(e.to_string()))? {
                f.write_all(&chunk).await.map_err(io)?;
            }
            f.flush().await.map_err(io)?;
            files.push(path);
        }
        if files.is_empty() {
            return Err(ApiError::bad("no files in the request"));
        }
        Ok(())
    }
    .await;
    if let Err(e) = result {
        let _ = tokio::fs::remove_dir_all(&dir).await;
        return Err(e);
    }
    let job = s.runner.submit(JobSpec::Upload { files, replace: q.replace }, Some(&name), &a.0).await?;
    Ok(accepted(job))
}

#[derive(Deserialize)]
struct Patterns {
    patterns: Vec<String>,
}

async fn remove_uploads(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
    Json(p): Json<Patterns>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if p.patterns.is_empty() {
        return Err(ApiError::bad("patterns must not be empty"));
    }
    let job = s.runner.submit(JobSpec::Remove { patterns: p.patterns }, Some(&name), &a.0).await?;
    Ok(accepted(job))
}

// ------------------------------------------------------- publications

async fn publications(State(s): State<AppState>) -> ApiResult {
    Ok(to_json(&s.runner.context().db.publications(None).await?))
}

#[derive(Deserialize)]
struct PublishBody {
    /// `#id`, `id` or another publication path.
    source: String,
}

async fn publish(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Path(path): Path<String>,
    Json(b): Json<PublishBody>,
) -> ApiResult {
    let snapshot = rr_sync::publish::promote(s.runner.context(), &path, &b.source).await?;
    audit_log(&s, &a, "publish", Some(&path), json!({"snapshot": snapshot})).await;
    Ok(Json(json!({"path": path, "snapshot": snapshot})))
}

async fn unpublish(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Path(path): Path<String>,
) -> ApiResult<StatusCode> {
    rr_sync::publish::unpublish(s.runner.context(), &path).await?;
    audit_log(&s, &a, "unpublish", Some(&path), json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

// --------------------------------------------------------------- jobs

#[derive(Deserialize)]
struct JobQuery {
    repository: Option<String>,
    state: Option<String>,
    limit: Option<i64>,
}

async fn jobs(State(s): State<AppState>, Query(q): Query<JobQuery>) -> ApiResult {
    let db = &s.runner.context().db;
    let repository_id = match &q.repository {
        Some(r) => Some(db.repository(r).await?.id),
        None => None,
    };
    let state = match &q.state {
        Some(st) => Some(st.parse::<JobState>().map_err(|_| ApiError::bad(format!("unknown state {st:?}")))?),
        None => None,
    };
    let jobs = db
        .jobs(&JobFilter { repository_id, state, limit: Some(q.limit.unwrap_or(100).clamp(1, 1000)), kind: None })
        .await?;
    let names = repository_names(db).await?;
    Ok(Json(Value::Array(jobs.iter().map(|j| job_value(j, &names)).collect())))
}

async fn job(State(s): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    let db = &s.runner.context().db;
    let job = db.job(id).await?;
    Ok(Json(job_value(&job, &repository_names(db).await?)))
}

async fn repository_names(db: &rr_db::Db) -> Result<HashMap<i64, String>, ApiError> {
    Ok(db.repositories().await?.into_iter().map(|r| (r.id, r.name)).collect())
}

/// A job row plus the repository name (`repository`).
fn job_value(job: &rr_db::JobRow, names: &HashMap<i64, String>) -> Value {
    let mut v = serde_json::to_value(job).unwrap_or_default();
    v["repository"] = job.repository_id.and_then(|r| names.get(&r)).map_or(Value::Null, |n| Value::String(n.clone()));
    v
}

async fn cancel_job(State(s): State<AppState>, Extension(a): Extension<Actor>, Path(id): Path<i64>) -> ApiResult {
    s.runner.context().db.job(id).await?;
    let cancelled = s.runner.cancel(id, &a.0).await?;
    if !cancelled {
        return Err(ApiError(StatusCode::CONFLICT, format!("job #{id} has already finished")));
    }
    audit_log(&s, &a, "job.cancel", Some(&format!("#{id}")), json!({})).await;
    Ok(Json(json!({"cancelled": id})))
}

#[derive(Deserialize)]
struct LogQuery {
    #[serde(default)]
    offset: u64,
}

/// Plain-text log from byte `offset`; `X-Log-Offset` is the offset to
/// continue from.
async fn job_log(State(s): State<AppState>, Path(id): Path<i64>, Query(q): Query<LogQuery>) -> ApiResult<Response> {
    s.runner.context().db.job(id).await?;
    let (text, next) = read_log(&s, id, q.offset).await;
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8".to_string()),
            (header::HeaderName::from_static("x-log-offset"), next.to_string()),
        ],
        text,
    )
        .into_response())
}

async fn read_log(s: &AppState, id: i64, offset: u64) -> (String, u64) {
    let path = s.runner.logs().path(id);
    let Ok(mut f) = tokio::fs::File::open(&path).await else { return (String::new(), offset) };
    if f.seek(std::io::SeekFrom::Start(offset)).await.is_err() {
        return (String::new(), offset);
    }
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf).await;
    // Only whole lines.
    let end = buf.iter().rposition(|b| *b == b'\n').map(|i| i + 1).unwrap_or(0);
    buf.truncate(end);
    (String::from_utf8_lossy(&buf).into_owned(), offset + end as u64)
}

/// Server-sent events: `log` (one per line) until the job finishes, then
/// `end` with the job record.
async fn job_events(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>>> {
    s.runner.context().db.job(id).await?;
    let (tx, rx) = tokio::sync::mpsc::channel::<Event>(256);
    tokio::spawn(async move {
        let mut offset = 0;
        loop {
            let job = s.runner.context().db.job(id).await.ok();
            let finished = job.as_ref().is_none_or(|j| !matches!(j.state, JobState::Queued | JobState::Running));
            let (text, next) = read_log(&s, id, offset).await;
            offset = next;
            for line in text.lines() {
                if tx.send(Event::default().event("log").data(line)).await.is_err() {
                    return;
                }
            }
            if finished {
                let data = job.map(|j| serde_json::to_string(&j).unwrap_or_default()).unwrap_or_default();
                let _ = tx.send(Event::default().event("end").data(data)).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (Ok(e), rx)) });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct GcRequest {
    #[serde(default)]
    dry_run: bool,
}

async fn gc(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    body: Option<Json<GcRequest>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let dry_run = body.map(|b| b.0).unwrap_or_default().dry_run;
    Ok(accepted(s.runner.submit(JobSpec::Gc { dry_run }, None, &a.0).await?))
}

async fn usage(State(s): State<AppState>) -> ApiResult {
    Ok(to_json(&rr_sync::maint::usage(s.runner.context()).await?))
}

async fn verify(State(s): State<AppState>, Extension(a): Extension<Actor>) -> ApiResult<(StatusCode, Json<Value>)> {
    Ok(accepted(s.runner.submit(JobSpec::Verify, None, &a.0).await?))
}

// --------------------------------------------------------------- keys

async fn keys(State(s): State<AppState>) -> ApiResult {
    Ok(to_json(&s.runner.context().db.signing_keys().await?))
}

#[derive(Deserialize)]
struct NewKey {
    name: String,
    uid: String,
    #[serde(default)]
    algo: Option<String>,
}

async fn create_key(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Json(k): Json<NewKey>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let algo = match k.algo.as_deref().unwrap_or("rsa4096") {
        "ed25519" => rr_pgp::KeyAlgo::Ed25519,
        "rsa4096" | "rsa" => rr_pgp::KeyAlgo::Rsa4096,
        other => return Err(ApiError::bad(format!("unknown algorithm {other:?} (ed25519, rsa4096)"))),
    };
    let row = rr_sync::keys::generate(s.runner.context(), &k.name, &k.uid, algo).await?;
    audit_log(&s, &a, "key.generate", Some(&k.name), json!({"fingerprint": row.fingerprint})).await;
    Ok((StatusCode::CREATED, to_json(&row)))
}

#[derive(Deserialize)]
struct ImportKey {
    name: String,
    /// The secret key, ASCII-armored.
    secret_key: String,
    #[serde(default)]
    passphrase: Option<String>,
}

/// Imports an existing secret key. The passphrase is used once to unlock
/// the key and is not stored or logged.
async fn import_key(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Json(k): Json<ImportKey>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let ctx = s.runner.context().clone();
    let row = rr_sync::keys::import(&ctx, &k.name, k.secret_key.as_bytes(), k.passphrase.as_deref()).await?;
    audit_log(&s, &a, "key.import", Some(&k.name), json!({"fingerprint": row.fingerprint})).await;
    Ok((StatusCode::CREATED, to_json(&row)))
}

/// The armored public key.
async fn key(State(s): State<AppState>, Path(name): Path<String>) -> ApiResult<Response> {
    let k = s.runner.context().db.signing_key(&name).await?;
    Ok(([(header::CONTENT_TYPE, "application/pgp-keys")], k.public_key).into_response())
}

async fn delete_key(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
) -> ApiResult<StatusCode> {
    rr_sync::keys::delete(s.runner.context(), &name).await?;
    audit_log(&s, &a, "key.delete", Some(&name), json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

/// `limit`, `action` (prefix) and `actor` (exact).
async fn audit(State(s): State<AppState>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let limit = q.get("limit").and_then(|l| l.parse().ok()).unwrap_or(100i64).clamp(1, 10_000);
    let nonempty = |k: &str| q.get(k).map(String::as_str).filter(|v| !v.is_empty());
    Ok(to_json(&s.runner.context().db.audit_search(limit, nonempty("action"), nonempty("actor")).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The OpenAPI document lists exactly the routes of the router.
    #[test]
    fn openapi_matches_routes() {
        let doc: Value = serde_json::from_str(OPENAPI).unwrap();
        let mut documented = Vec::new();
        for (path, ops) in doc["paths"].as_object().unwrap() {
            for method in ops.as_object().unwrap().keys().filter(|k| *k != "parameters") {
                documented.push((method.clone(), path.clone()));
            }
        }
        let mut routes: Vec<(String, String)> = ROUTES.iter().map(|(m, p, _)| (m.to_string(), p.to_string())).collect();
        documented.sort();
        routes.sort();
        assert_eq!(documented, routes);
        assert_eq!(doc["info"]["version"], env!("CARGO_PKG_VERSION"));
    }
}
