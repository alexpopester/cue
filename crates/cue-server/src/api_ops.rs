//! Operations endpoints (DESIGN §11, §15): storage, retention, and the
//! phase 6 features built on them.

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Extension, State};
use axum::response::Response;
use axum::routing::{get, post};
use serde_json::json;

use crate::AppState;
use crate::api::{ApiResult, internal, ok, require_admin};
use crate::auth::Identity;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/admin/storage", get(storage))
        .route("/admin/retention", post(run_retention))
        .route("/admin/notifications", get(notification_log))
        .route("/runs/{id}/artifacts", get(list_artifacts))
        .route("/runs/{id}/artifacts/{*path}", get(download_artifact))
        .route("/runs/{id}/links", post(create_link))
        .route("/schedules", get(list_schedules).post(create_schedule))
        .route(
            "/schedules/{id}",
            axum::routing::patch(update_schedule).delete(delete_schedule),
        )
}

/// Total size of regular files under `dir` (symlinks are not followed).
fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_bytes(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

async fn storage(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
) -> ApiResult<Response> {
    require_admin(&id)?;
    let runs = st.store.count_runs().map_err(internal)?;
    let (runs_dir, data_dir) = (st.runner.runs_dir.clone(), st.data_dir.clone());
    let (runs_bytes, database_bytes) = tokio::task::spawn_blocking(move || {
        let db: u64 = ["cue.db", "cue.db-wal", "cue.db-shm"]
            .iter()
            .filter_map(|f| std::fs::metadata(data_dir.join(f)).ok())
            .map(|m| m.len())
            .sum();
        (dir_bytes(&runs_dir), db)
    })
    .await
    .map_err(internal)?;
    let (free_bytes, low_disk) = st.runner.disk().unwrap_or((0, false));
    let r = &st.retention;
    ok(json!({
        "runs": runs,
        "runs_bytes": runs_bytes,
        "database_bytes": database_bytes,
        "free_bytes": free_bytes,
        "min_free_bytes": st.runner.min_free_space,
        "low_disk": low_disk,
        "retention": {
            "keep_days": r.keep_days,
            "keep_runs": r.keep_runs,
            "keep_artifacts_days": r.keep_artifacts_days,
            "audit_keep_days": r.audit_keep_days,
        },
    }))
}

async fn run_retention(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
) -> ApiResult<Response> {
    require_admin(&id)?;
    let s = st.clone();
    let report = tokio::task::spawn_blocking(move || s.prune_now())
        .await
        .map_err(internal)?
        .map_err(internal)?;
    crate::api::audit(&st, &id, "retention.run", None, json!(report));
    ok(serde_json::to_value(report).map_err(internal)?)
}

/// Prometheus scrape endpoint. Disabled unless `[metrics] enabled = true`;
/// with `token_file`, requires that bearer token.
pub async fn metrics(State(st): State<Arc<AppState>>, headers: axum::http::HeaderMap) -> Response {
    use axum::http::{StatusCode, header};
    use axum::response::IntoResponse;
    if !st.metrics_cfg.enabled {
        return crate::api::problem(StatusCode::NOT_FOUND, "Not found", "metrics are disabled");
    }
    if let Some(token) = &st.metrics_cfg.token {
        let sent = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        if !sent.is_some_and(|s| crate::secret::ct_eq(s.trim(), token)) {
            return crate::api::unauthorized(
                "metrics need the bearer token from metrics.token_file",
            );
        }
    }
    let count = |s| {
        st.store
            .runs_in_state(s)
            .map(|r| r.len() as i64)
            .unwrap_or(0)
    };
    let loaded = st.loaded();
    let body = st.metrics.render(&crate::metrics::Gauges {
        active: count(cue_core::run::RunState::Running),
        queued: count(cue_core::run::RunState::Queued),
        scripts: loaded.scripts.len(),
        config_errors: loaded.errors.len(),
    });
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Artifacts (DESIGN §8.1)
// ---------------------------------------------------------------------------

/// Signed links are valid this long.
const LINK_TTL_MS: i64 = 10 * 60 * 1000;

fn artifacts_dir(st: &AppState, run: cue_core::ids::RunId) -> std::path::PathBuf {
    st.runner
        .runs_dir
        .join(run.to_string())
        .join(cue_core::spec::ARTIFACTS)
}

async fn list_artifacts(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    axum::extract::Path(run_id): axum::extract::Path<String>,
) -> ApiResult<Response> {
    let row = crate::api::visible_run(&st, &id, &run_id)?;
    let dir = artifacts_dir(&st, row.id);
    let items = tokio::task::spawn_blocking(move || crate::artifacts::list(&dir))
        .await
        .map_err(internal)?;
    let patterns = st
        .loaded()
        .scripts
        .get(&row.script_id)
        .map(|s| s.artifacts.clone())
        .unwrap_or_default();
    let declared = crate::artifacts::declared(&patterns, &items);
    ok(json!({ "items": items, "declared": declared }))
}

/// Stream a file with headers that keep active content away from the session.
async fn serve_file(path: std::path::PathBuf, rel: &str) -> Response {
    use axum::http::{HeaderValue, StatusCode, header};
    use axum::response::IntoResponse;
    use tokio::io::AsyncReadExt;
    let Ok(mut file) = tokio::fs::File::open(&path).await else {
        return crate::api::problem(StatusCode::NOT_FOUND, "Not found", "artifact not found");
    };
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    let mime = crate::artifacts::mime(rel);
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(4);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match file.read(&mut buf).await {
                Ok(0) => return,
                Ok(n) => {
                    if tx
                        .send(Ok(axum::body::Bytes::copy_from_slice(&buf[..n])))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    return;
                }
            }
        }
    });
    let name = rel
        .rsplit('/')
        .next()
        .unwrap_or("artifact")
        .replace(['"', '\\', '\r', '\n'], "_");
    let inline = mime.starts_with("text/")
        || mime.starts_with("image/")
        || mime == "application/pdf"
        || mime == "application/json";
    let mut resp = axum::body::Body::from_stream(crate::api::RxStream(rx)).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!(
        "{}; filename=\"{name}\"",
        if inline { "inline" } else { "attachment" }
    )) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    if crate::artifacts::needs_sandbox(mime) {
        h.insert(
            "content-security-policy",
            HeaderValue::from_static("sandbox"),
        );
    }
    resp
}

async fn download_artifact(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    axum::extract::Path((run_id, rel)): axum::extract::Path<(String, String)>,
) -> ApiResult<Response> {
    let row = crate::api::visible_run(&st, &id, &run_id)?;
    let file = crate::artifacts::resolve(&artifacts_dir(&st, row.id), &rel)
        .ok_or_else(|| crate::api::not_found("artifact"))?;
    Ok(serve_file(file, &rel).await)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkReq {
    path: String,
}

async fn create_link(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    axum::extract::Path(run_id): axum::extract::Path<String>,
    body: axum::body::Bytes,
) -> ApiResult<Response> {
    let req: LinkReq = crate::api::parse_body(&body)?;
    let row = crate::api::visible_run(&st, &id, &run_id)?;
    crate::artifacts::resolve(&artifacts_dir(&st, row.id), &req.path)
        .ok_or_else(|| crate::api::not_found("artifact"))?;
    let expires = cue_core::now_ms() + LINK_TTL_MS;
    let token = st.links.sign(row.id, &req.path, expires);
    Ok(crate::api::json_resp(
        axum::http::StatusCode::CREATED,
        json!({ "url": format!("/a/{token}"), "expires_at": expires }),
    ))
}

/// `/a/{token}`: a signed, short-lived artifact link (no session needed).
pub async fn signed_artifact(
    State(st): State<Arc<AppState>>,
    axum::extract::Path(token): axum::extract::Path<String>,
) -> Response {
    let found = st
        .links
        .verify(&token, cue_core::now_ms())
        .and_then(|(run, rel)| {
            crate::artifacts::resolve(&artifacts_dir(&st, run), &rel).map(|f| (f, rel))
        });
    match found {
        Some((file, rel)) => serve_file(file, &rel).await,
        None => crate::api::problem(
            axum::http::StatusCode::NOT_FOUND,
            "Not found",
            "link is invalid or expired",
        ),
    }
}

// ---------------------------------------------------------------------------
// Schedules (DESIGN §11.1)
// ---------------------------------------------------------------------------

/// User schedules can't fire more often than this (file ones can).
const MIN_USER_INTERVAL_S: i64 = 60;

fn can_edit_schedule(st: &AppState, id: &Identity, row: &crate::store::ScheduleRow) -> bool {
    id.admin()
        || (row.owner_id.is_some() && row.owner_id == id.user_id)
        || (row.owner_id.is_none() && st.auth.mode() == cue_core::config::AuthMode::None)
}

fn state_json(st: &AppState, key: &str) -> serde_json::Value {
    let s = st.store.schedule_state(key).ok().flatten();
    json!({
        "next_at": s.as_ref().and_then(|s| s.next_at),
        "last_fired_at": s.as_ref().and_then(|s| s.last_fired_at),
        "last_run_id": s.as_ref().and_then(|s| s.last_run_id.clone()),
        "last_error": s.as_ref().and_then(|s| s.last_error.clone()),
    })
}

fn merge(mut a: serde_json::Value, b: serde_json::Value) -> serde_json::Value {
    if let (serde_json::Value::Object(a), serde_json::Value::Object(b)) = (&mut a, b) {
        a.extend(b);
    }
    a
}

fn user_schedule_view(
    st: &AppState,
    id: &Identity,
    row: &crate::store::ScheduleRow,
) -> serde_json::Value {
    let key = format!("user:{}", row.id);
    let mut v = json!({
        "key": key,
        "kind": "user",
        "id": row.id,
        "script": row.script_id,
        "name": row.name,
        "when": row.when_spec,
        "timezone": row.timezone,
        "on_missed": row.on_missed,
        "enabled": row.enabled,
        "params": row.params,
        "owner": row.owner.clone().unwrap_or_else(|| "anonymous".into()),
        "created_at": row.created_at,
        "can_edit": can_edit_schedule(st, id, row),
    });
    v = merge(v, state_json(st, &key));
    // A paused schedule has no next run.
    if !row.enabled {
        v["next_at"] = serde_json::Value::Null;
    }
    v
}

async fn list_schedules(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
) -> ApiResult<Response> {
    let mut items = Vec::new();
    let loaded = st.loaded();
    for script in loaded.scripts.values() {
        if script.schedules.is_empty()
            || !st.auth.perms(&id, script).has(cue_core::access::Perm::View)
        {
            continue;
        }
        for s in &script.schedules {
            let key = format!("file:{}:{}", script.id, s.name);
            let mut v = merge(
                json!({
                    "key": key,
                    "kind": "file",
                    "id": null,
                    "script": script.id,
                    "name": s.name,
                    "when": s.when_src,
                    "timezone": s.timezone,
                    "on_missed": s.on_missed,
                    "enabled": s.enabled,
                    "params": s.params,
                    "owner": s.run_as,
                    "can_edit": false,
                }),
                state_json(&st, &key),
            );
            if !s.enabled {
                v["next_at"] = serde_json::Value::Null;
            }
            items.push(v);
        }
    }
    for row in st.store.schedules(None).map_err(internal)? {
        if can_edit_schedule(&st, &id, &row) {
            items.push(user_schedule_view(&st, &id, &row));
        }
    }
    ok(json!({ "items": items }))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSchedule {
    script: String,
    name: Option<String>,
    when: String,
    timezone: Option<String>,
    #[serde(default)]
    params: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    on_missed: cue_core::config::OnMissed,
}

fn invalid(detail: &str) -> crate::api::ApiError {
    crate::api::ApiError::from(crate::api::problem(
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "Invalid schedule",
        detail,
    ))
}

async fn create_schedule(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    body: axum::body::Bytes,
) -> ApiResult<Response> {
    use cue_core::access::Perm;
    use cue_core::config::ParamKind;
    let req: CreateSchedule = crate::api::parse_body(&body)?;
    let loaded = st.loaded();
    let script = loaded
        .scripts
        .get(&req.script)
        .cloned()
        .ok_or_else(|| crate::api::not_found("script"))?;
    let perms = st.auth.perms(&id, &script);
    if !perms.has(Perm::View) {
        return Err(crate::api::not_found("script"));
    }
    if !perms.has(Perm::Schedule) || !perms.has(Perm::Run) {
        return Err(crate::api::forbidden("you may not schedule this script"));
    }
    // Schedules run as a person; service tokens and anonymous users outside
    // `none` mode have nobody to run as.
    let owner_id = match (id.user_id, st.auth.mode()) {
        (Some(uid), _) => Some(uid),
        (None, cue_core::config::AuthMode::None) => None,
        (None, _) => return Err(crate::api::forbidden("schedules need a user account")),
    };
    let when = cue_core::cron::When::parse(&req.when).map_err(|e| invalid(&e))?;
    if when
        .min_interval_secs()
        .is_some_and(|s| s < MIN_USER_INTERVAL_S)
    {
        return Err(invalid("schedules must be at least 1 minute apart"));
    }
    let timezone = req.timezone.clone().unwrap_or_else(|| "UTC".into());
    let tz = cue_core::tz::Tz::load(&timezone).map_err(|e| invalid(&e))?;
    if crate::schedules::next_ms(&when, &tz, cue_core::now_ms()).is_none() {
        return Err(invalid("that time is in the past (or never happens)"));
    }
    // Secrets would have to be stored to schedule them, and Cue never stores secrets.
    if let Some(p) = script
        .params
        .iter()
        .find(|p| p.kind == ParamKind::Secret && (p.required || req.params.contains_key(&p.name)))
    {
        return Err(invalid(&format!(
            "{} has a secret parameter ({}), and secret parameters can't be scheduled",
            script.id, p.name
        )));
    }
    if let Some(p) = script
        .params
        .iter()
        .find(|p| p.upload_limits().is_some() && (p.required || req.params.contains_key(&p.name)))
    {
        return Err(invalid(&format!(
            "{} has a file parameter ({}), and uploads can't be scheduled",
            script.id, p.name
        )));
    }
    if let Some(k) = req.params.keys().find(|k| script.param(k).is_none()) {
        return Err(invalid(&format!("unknown parameter {k:?}")));
    }
    let res = st.resolver.resolve(&script, &req.params).await;
    if !res.errors.is_empty() {
        return Err(crate::api::ApiError::from(crate::api::problem_with(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid parameters",
            "one or more parameters are invalid",
            Some(json!({ "errors": res.errors })),
        )));
    }
    let name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(req.when.trim());
    if name.chars().count() > 100 {
        return Err(invalid("name must be at most 100 characters"));
    }
    let mut row = crate::store::ScheduleRow {
        id: 0,
        owner_id,
        owner: None,
        script_id: script.id.to_string(),
        name: name.to_string(),
        when_spec: req.when.trim().to_string(),
        timezone,
        params: serde_json::Value::Object(req.params),
        on_missed: req.on_missed,
        enabled: true,
        created_at: cue_core::now_ms(),
    };
    row.id = st.store.create_schedule(&row).map_err(internal)?;
    let row = st.store.schedule(row.id).map_err(internal)?.unwrap_or(row);
    crate::api::audit(
        &st,
        &id,
        "schedule.create",
        Some(&row.id.to_string()),
        json!({"script": row.script_id, "when": row.when_spec}),
    );
    Ok(crate::api::json_resp(
        axum::http::StatusCode::CREATED,
        user_schedule_view(&st, &id, &row),
    ))
}

/// A user schedule the caller may change, or 404.
fn editable_schedule(
    st: &AppState,
    id: &Identity,
    sid: &str,
) -> ApiResult<crate::store::ScheduleRow> {
    let sid: i64 = sid.parse().map_err(|_| crate::api::not_found("schedule"))?;
    let row = st
        .store
        .schedule(sid)
        .map_err(internal)?
        .ok_or_else(|| crate::api::not_found("schedule"))?;
    if !can_edit_schedule(st, id, &row) {
        return Err(crate::api::not_found("schedule"));
    }
    Ok(row)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateSchedule {
    enabled: Option<bool>,
}

async fn update_schedule(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    axum::extract::Path(sid): axum::extract::Path<String>,
    body: axum::body::Bytes,
) -> ApiResult<Response> {
    let req: UpdateSchedule = crate::api::parse_body(&body)?;
    let row = editable_schedule(&st, &id, &sid)?;
    if let Some(enabled) = req.enabled {
        st.store
            .set_schedule_enabled(row.id, enabled)
            .map_err(internal)?;
        if enabled {
            // Resuming starts from now, not from whatever was missed.
            let _ = st
                .store
                .delete_schedule_state_key(&format!("user:{}", row.id));
        }
        crate::api::audit(
            &st,
            &id,
            if enabled {
                "schedule.resume"
            } else {
                "schedule.pause"
            },
            Some(&row.id.to_string()),
            json!({}),
        );
    }
    let row = st.store.schedule(row.id).map_err(internal)?.unwrap_or(row);
    ok(user_schedule_view(&st, &id, &row))
}

async fn delete_schedule(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    axum::extract::Path(sid): axum::extract::Path<String>,
) -> ApiResult<Response> {
    let row = editable_schedule(&st, &id, &sid)?;
    st.store.delete_schedule(row.id).map_err(internal)?;
    crate::api::audit(
        &st,
        &id,
        "schedule.delete",
        Some(&row.id.to_string()),
        json!({}),
    );
    Ok(axum::response::IntoResponse::into_response(
        axum::http::StatusCode::NO_CONTENT,
    ))
}

/// Recent notification deliveries, newest first (DESIGN §11.2).
async fn notification_log(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
) -> ApiResult<Response> {
    require_admin(&id)?;
    ok(json!({ "items": st.notifier.recent() }))
}
