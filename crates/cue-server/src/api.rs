//! REST API v1 (DESIGN §12). Errors are RFC 9457 problem+json.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use cue_core::access::{Perm, PermSet};
use cue_core::config::{ParamKind, Script, Source};
use cue_core::ids::RunId;
use cue_core::run::RunState;
use cue_core::spec::{self, FrameReader, Stream};
use serde::Deserialize;
use serde_json::{Value as J, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::mpsc;

use crate::AppState;
use crate::auth::{Identity, can_stop_run, can_view_run};
use crate::resolve::render_launch;
use crate::runner::{StopError, SubmitError};
use crate::store::{Reservation, RunFilter, RunRow, Visibility};

pub const OPENAPI: &str = include_str!("../../../docs/openapi.json");

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/", get(index))
        .route("/openapi.json", get(openapi))
        .route("/scripts", get(list_scripts))
        .route("/scripts/{id}", get(get_script))
        .route("/scripts/{id}/resolve", post(resolve))
        .route("/runs", get(list_runs).post(create_run))
        .route("/runs/{id}", get(get_run))
        .route("/runs/{id}/stop", post(stop_run))
        .route("/runs/{id}/kill", post(kill_run))
        .route("/runs/{id}/retry", post(retry_run))
        .route("/runs/{id}/output", get(run_output))
        .route("/events", get(events))
        .route("/admin/config", get(config_status))
        .merge(crate::api_auth::routes())
        .merge(crate::api_ops::routes())
        .merge(crate::api_term::routes())
        .merge(crate::api_uploads::routes())
        .fallback(|| async { problem(StatusCode::NOT_FOUND, "Not found", "no such API route") })
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Boxed so `Result<_, ApiError>` stays small.
pub struct ApiError(Box<Response>);

impl From<Response> for ApiError {
    fn from(r: Response) -> Self {
        Self(Box::new(r))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        *self.0
    }
}

pub(crate) fn problem_with(
    status: StatusCode,
    title: &str,
    detail: &str,
    extra: Option<J>,
) -> Response {
    let mut body = json!({ "type": "about:blank", "title": title, "status": status.as_u16(), "detail": detail });
    if let (Some(J::Object(extra)), J::Object(b)) = (extra, &mut body) {
        b.extend(extra);
    }
    (
        status,
        [(header::CONTENT_TYPE, "application/problem+json")],
        body.to_string(),
    )
        .into_response()
}

pub(crate) fn problem(status: StatusCode, title: &str, detail: &str) -> Response {
    problem_with(status, title, detail, None)
}

pub(crate) fn unauthorized(detail: &str) -> Response {
    problem(StatusCode::UNAUTHORIZED, "Unauthorized", detail)
}

pub(crate) fn forbidden(detail: &str) -> ApiError {
    ApiError::from(problem(StatusCode::FORBIDDEN, "Forbidden", detail))
}

pub(crate) fn not_found(what: &str) -> ApiError {
    ApiError::from(problem(
        StatusCode::NOT_FOUND,
        "Not found",
        &format!("{what} not found"),
    ))
}

pub(crate) fn internal(e: impl std::fmt::Display) -> ApiError {
    crate::warn!("internal error: {e}");
    ApiError::from(problem(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Internal error",
        "see server log",
    ))
}

pub(crate) type ApiResult<T> = Result<T, ApiError>;

pub(crate) fn json_resp(status: StatusCode, v: J) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        v.to_string(),
    )
        .into_response()
}

pub(crate) fn ok(v: J) -> ApiResult<Response> {
    Ok(json_resp(StatusCode::OK, v))
}

pub(crate) fn parse_body<T: for<'de> Deserialize<'de>>(body: &Bytes) -> ApiResult<T> {
    let src = if body.is_empty() {
        &b"{}"[..]
    } else {
        &body[..]
    };
    serde_json::from_slice(src).map_err(|e| {
        ApiError::from(problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid request body",
            &e.to_string(),
        ))
    })
}

fn parse_run_id(s: &str) -> ApiResult<RunId> {
    s.parse().map_err(|_| not_found("run"))
}

// ---------------------------------------------------------------------------
// Views
// ---------------------------------------------------------------------------

fn script_summary(s: &Script) -> J {
    json!({ "id": s.id, "name": s.name, "description": s.description, "tags": s.tags, "group": s.group })
}

fn param_view(p: &cue_core::config::Param) -> J {
    // Type-specific constraints, minus `options` (sources are resolved server-side).
    let mut v = serde_json::to_value(&p.kind).unwrap_or(json!({}));
    if let J::Object(m) = &mut v {
        m.remove("options");
        m.insert("name".into(), json!(p.name));
        m.insert("label".into(), json!(p.label));
        m.insert("description".into(), json!(p.description));
        m.insert("required".into(), json!(p.required));
        m.insert("group".into(), json!(p.group));
        let default = if p.kind == ParamKind::Secret {
            J::Null
        } else {
            p.default.as_ref().map(|d| d.to_json()).unwrap_or(J::Null)
        };
        m.insert("default".into(), default);
        m.insert(
            "visible_if".into(),
            serde_json::to_value(&p.visible_if).unwrap_or(J::Null),
        );
        m.insert("depends_on".into(), json!(p.deps));
        m.insert(
            "dynamic".into(),
            json!(p.source.as_ref().is_some_and(Source::is_dynamic)),
        );
        if let Some(Source::Static(opts)) = &p.source {
            m.insert("options".into(), json!(opts));
        }
        if let Some((max, _)) = p.upload_limits() {
            m.insert("max_bytes".into(), json!(max));
        }
    }
    v
}

fn script_detail(s: &Script) -> J {
    let params: Vec<J> = s.params.iter().map(param_view).collect();
    let mut v = script_summary(s);
    if let J::Object(m) = &mut v {
        m.insert("hash".into(), json!(s.hash));
        m.insert(
            "timeout_ms".into(),
            json!(s.timeout.map(|d| d.as_millis() as u64)),
        );
        m.insert("max_concurrent".into(), json!(s.max_concurrent));
        m.insert("interactive".into(), json!(s.interactive));
        m.insert("params".into(), json!(params));
    }
    v
}

fn run_view(r: &RunRow) -> J {
    serde_json::to_value(r).unwrap_or(J::Null)
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn index() -> ApiResult<Response> {
    ok(json!({
        "name": "cue",
        "version": env!("CARGO_PKG_VERSION"),
        "runner_protocol": cue_core::RUNNER_PROTOCOL_VERSION,
    }))
}

async fn openapi() -> Response {
    ([(header::CONTENT_TYPE, "application/json")], OPENAPI).into_response()
}

/// A script `id` may see (`view`), or 404 so hidden scripts look missing.
pub(crate) fn visible_script(
    st: &AppState,
    id: &Identity,
    script_id: &str,
) -> ApiResult<(Arc<Script>, PermSet)> {
    let loaded = st.loaded();
    let script = loaded
        .scripts
        .get(script_id)
        .cloned()
        .ok_or_else(|| not_found("script"))?;
    let perms = st.auth.perms(id, &script);
    if !perms.has(Perm::View) {
        return Err(not_found("script"));
    }
    Ok((script, perms))
}

/// A run `id` may see, or 404.
pub(crate) fn visible_run(st: &AppState, id: &Identity, run_id: &str) -> ApiResult<RunRow> {
    let run_id = parse_run_id(run_id)?;
    let row = st
        .store
        .get_run(run_id)
        .map_err(internal)?
        .ok_or_else(|| not_found("run"))?;
    if !can_view_run(st, id, &row) {
        return Err(not_found("run"));
    }
    Ok(row)
}

fn run_view_for(st: &AppState, id: &Identity, r: &RunRow) -> J {
    let mut v = run_view(r);
    if let J::Object(m) = &mut v {
        m.insert("can_stop".into(), json!(can_stop_run(st, id, r)));
        let interactive = st
            .loaded()
            .scripts
            .get(&r.script_id)
            .is_some_and(|s| s.interactive);
        m.insert("interactive".into(), json!(interactive));
    }
    v
}

async fn list_scripts(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
) -> ApiResult<Response> {
    let loaded = st.loaded();
    let items: Vec<J> = loaded
        .scripts
        .values()
        .filter(|s| st.auth.perms(&id, s).has(Perm::View))
        .map(|s| script_summary(s))
        .collect();
    ok(json!({ "items": items }))
}

async fn get_script(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    Path(script_id): Path<String>,
) -> ApiResult<Response> {
    let (s, perms) = visible_script(&st, &id, &script_id)?;
    let mut v = script_detail(&s);
    if let J::Object(m) = &mut v {
        m.insert("permissions".into(), json!(perms.names()));
    }
    ok(v)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolveReq {
    #[serde(default)]
    values: serde_json::Map<String, J>,
}

async fn resolve(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    Path(script_id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    let req: ResolveReq = parse_body(&body)?;
    let (script, perms) = visible_script(&st, &id, &script_id)?;
    // Resolving can execute command sources, so it needs `run`.
    if !perms.has(Perm::Run) {
        return Err(forbidden("you may view this script but not run it"));
    }
    let r = st.resolver.resolve(&script, &req.values).await;
    ok(serde_json::to_value(&r).map_err(internal)?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRun {
    script: String,
    #[serde(default)]
    params: serde_json::Map<String, J>,
}

async fn create_run(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    let Some(raw) = headers.get("idempotency-key") else {
        let row = submit_run(&st, &id, &body).await?;
        return Ok(json_resp(StatusCode::CREATED, run_view_for(&st, &id, &row)));
    };
    // Idempotency-Key: a retried request gets the run the first one created.
    let key = raw
        .to_str()
        .ok()
        .filter(|k| {
            !k.is_empty() && k.len() <= 255 && k.bytes().all(|b| (0x21..=0x7e).contains(&b))
        })
        .ok_or_else(|| {
            ApiError::from(problem(
                StatusCode::BAD_REQUEST,
                "Invalid Idempotency-Key",
                "use 1-255 printable ASCII characters, e.g. a UUID",
            ))
        })?;
    // Compare requests by content, not formatting.
    let canonical = serde_json::from_slice::<J>(&body)
        .map(|v| v.to_string())
        .unwrap_or_else(|_| String::from_utf8_lossy(&body).into_owned());
    let hash = crate::secret::hmac_sha256_hex(b"cue-idempotency", canonical.as_bytes());
    match st
        .store
        .reserve_idempotency(&id.user, key, &hash)
        .map_err(internal)?
    {
        Reservation::New => match submit_run(&st, &id, &body).await {
            Ok(row) => {
                st.store
                    .complete_idempotency(&id.user, key, &row.id.to_string())
                    .map_err(internal)?;
                Ok(json_resp(StatusCode::CREATED, run_view_for(&st, &id, &row)))
            }
            Err(e) => {
                let _ = st.store.release_idempotency(&id.user, key);
                Err(e)
            }
        },
        Reservation::Done(run_id) => {
            let row = visible_run(&st, &id, &run_id)?;
            let mut resp = json_resp(StatusCode::OK, run_view_for(&st, &id, &row));
            resp.headers_mut().insert(
                "idempotent-replayed",
                axum::http::HeaderValue::from_static("true"),
            );
            Ok(resp)
        }
        Reservation::InProgress => Err(ApiError::from(problem(
            StatusCode::CONFLICT,
            "Request in progress",
            "a request with this Idempotency-Key is still being processed",
        ))),
        Reservation::Mismatch => Err(ApiError::from(problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Idempotency-Key reused",
            "this Idempotency-Key was already used for a different request",
        ))),
    }
}

/// Validate and start a run from a `POST /runs` body.
async fn submit_run(st: &Arc<AppState>, id: &Identity, body: &Bytes) -> ApiResult<RunRow> {
    start_run(st, id, parse_body(body)?, None).await
}

/// Resolve, validate and start a run (`trigger` defaults to manual/api).
async fn start_run(
    st: &Arc<AppState>,
    id: &Identity,
    req: CreateRun,
    trigger: Option<String>,
) -> ApiResult<RunRow> {
    let (script, perms) = visible_script(st, id, &req.script)?;
    if !perms.has(Perm::Run) {
        return Err(forbidden("you may view this script but not run it"));
    }
    let loaded = st.loaded();
    let unknown: Vec<&String> = req
        .params
        .keys()
        .filter(|k| script.param(k).is_none())
        .collect();
    if !unknown.is_empty() {
        let errors: BTreeMap<&String, &str> = unknown
            .into_iter()
            .map(|k| (k, "unknown parameter"))
            .collect();
        return Err(ApiError::from(problem_with(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid parameters",
            "one or more parameters are invalid",
            Some(json!({ "errors": errors })),
        )));
    }
    // Always re-resolve server-side: the client's view is never trusted.
    let res = st.resolver.resolve(&script, &req.params).await;
    if !res.errors.is_empty() {
        return Err(ApiError::from(problem_with(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid parameters",
            "one or more parameters are invalid",
            Some(json!({ "errors": res.errors })),
        )));
    }
    // `file` parameters: claim the uploads and point at their run-dir copies.
    let mut values = res.values;
    let run_id = cue_core::ids::RunId::new();
    let run_dir = st.runner.runs_dir.join(run_id.to_string());
    let claimed = crate::api_uploads::claim_inputs(st, &id.user, &script, &mut values, &run_dir)
        .map_err(|errors| {
            ApiError::from(problem_with(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Invalid parameters",
                "one or more parameters are invalid",
                Some(json!({ "errors": errors })),
            ))
        })?;
    let mut launch = render_launch(&script, &values).map_err(|e| {
        claimed.restore(st);
        ApiError::from(problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Cannot build command",
            &e,
        ))
    })?;
    if let J::Object(m) = &mut launch.display_params {
        for r in &claimed.rows {
            m.insert(r.param.clone(), J::String(r.name.clone()));
        }
    }
    launch.run_id = Some(run_id);
    launch.inputs = claimed.inputs(&st.data_dir);
    let trigger = trigger.unwrap_or_else(|| (if id.is_token() { "api" } else { "manual" }).into());
    match st
        .runner
        .submit(&script, launch, &id.user, &trigger, &loaded)
        .await
    {
        Ok(row) => {
            audit(
                st,
                id,
                "run.create",
                Some(&row.id.to_string()),
                json!({"script": row.script_id}),
            );
            Ok(row)
        }
        Err(SubmitError::LimitReached(msg)) => {
            claimed.restore(st);
            Err(ApiError::from(problem(
                StatusCode::CONFLICT,
                "Concurrency limit reached",
                &msg,
            )))
        }
        Err(SubmitError::LowDisk(msg)) => {
            claimed.restore(st);
            Err(ApiError::from(problem(
                StatusCode::INSUFFICIENT_STORAGE,
                "Low disk space",
                &msg,
            )))
        }
        Err(SubmitError::OsUser(msg)) => {
            claimed.restore(st);
            Err(ApiError::from(problem(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Script misconfigured",
                &msg,
            )))
        }
        Err(SubmitError::Io(e)) => Err(internal(e)),
    }
}

/// Trigger kinds `?trigger=` accepts (a full trigger like `schedule:user:3` works too).
const TRIGGER_KINDS: [&str; 4] = ["manual", "api", "schedule", "retry_of"];

/// A history time bound: ms since the epoch, or `2026-11-30`, `2026-11-30T14:00[:00][Z]` (UTC).
fn parse_time(s: &str) -> Result<i64, String> {
    if let Ok(ms) = s.parse::<i64>() {
        return Ok(ms);
    }
    let t = s.trim_end_matches('Z');
    let t = if t.len() == 10 {
        format!("{t}T00:00")
    } else {
        t.to_string()
    };
    cue_core::cron::parse_at(&t)
        .map(|secs| secs * 1000)
        .map_err(|_| format!("{s:?} isn't a time: use ms since the epoch or a date like 2026-11-30 or 2026-11-30T14:00Z"))
}

#[derive(Deserialize, Default)]
struct ListQuery {
    script: Option<String>,
    state: Option<String>,
    user: Option<String>,
    trigger: Option<String>,
    since: Option<String>,
    until: Option<String>,
    result: Option<String>,
    q: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
}

/// Which runs `id` may list (None = all).
fn visibility(st: &AppState, id: &Identity) -> Option<Visibility> {
    if id.admin() {
        return None;
    }
    let mut v = Visibility {
        user: id.user.clone(),
        ..Default::default()
    };
    for s in st.loaded().scripts.values() {
        let p = st.auth.perms(id, s);
        if p.has(Perm::ViewRunsAll) {
            v.all_scripts.push(s.id.to_string());
        } else if p.has(Perm::ViewRunsOwn) {
            v.own_scripts.push(s.id.to_string());
        }
    }
    Some(v)
}

async fn list_runs(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Response> {
    let bad = |m: String| {
        ApiError::from(problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid filter",
            &m,
        ))
    };
    if let Some(t) = q.trigger.as_deref().filter(|s| !s.is_empty())
        && !TRIGGER_KINDS.contains(&t)
        && !TRIGGER_KINDS
            .iter()
            .any(|k| t.starts_with(&format!("{k}:")))
    {
        return Err(bad(format!(
            "unknown trigger {t:?} (use {})",
            TRIGGER_KINDS.join(", ")
        )));
    }
    if let Some(r) = q.result.as_deref().filter(|s| !s.is_empty())
        && !cue_core::result::STATUSES.contains(&r)
    {
        return Err(bad(format!(
            "unknown result status {r:?} (use {})",
            cue_core::result::STATUSES.join(", ")
        )));
    }
    let since = q
        .since
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(parse_time)
        .transpose()
        .map_err(bad)?;
    let until = q
        .until
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(parse_time)
        .transpose()
        .map_err(bad)?;
    let state = match q.state.as_deref() {
        None | Some("") => None,
        Some(s) => Some(serde_json::from_value::<RunState>(json!(s)).map_err(|_| {
            ApiError::from(problem(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Invalid filter",
                &format!("unknown state {s:?}"),
            ))
        })?),
    };
    let page = st
        .store
        .list_runs(&RunFilter {
            script: q.script.filter(|s| !s.is_empty()),
            state,
            q: q.q.filter(|s| !s.is_empty()),
            user: q.user.filter(|s| !s.is_empty()),
            trigger: q.trigger.filter(|s| !s.is_empty()),
            since,
            until,
            result_status: q.result.filter(|s| !s.is_empty()),
            cursor: q.cursor.filter(|s| !s.is_empty()),
            limit: q.limit.unwrap_or(50),
            visible: visibility(&st, &id),
        })
        .map_err(internal)?;
    let items: Vec<J> = page
        .items
        .iter()
        .map(|r| run_view_for(&st, &id, r))
        .collect();
    ok(json!({ "items": items, "next_cursor": page.next_cursor }))
}

async fn get_run(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    Path(run_id): Path<String>,
) -> ApiResult<Response> {
    let row = visible_run(&st, &id, &run_id)?;
    ok(with_result(&st, run_view_for(&st, &id, &row), row.id))
}

async fn stop_impl(
    st: Arc<AppState>,
    id: Identity,
    run_id: String,
    kill: bool,
) -> ApiResult<Response> {
    let row = visible_run(&st, &id, &run_id)?;
    if !can_stop_run(&st, &id, &row) {
        return Err(forbidden("you may not stop this run"));
    }
    match st.runner.stop(row.id, kill).await {
        Ok(row) => {
            let action = if kill { "run.kill" } else { "run.stop" };
            audit(&st, &id, action, Some(&row.id.to_string()), json!({}));
            Ok(json_resp(
                StatusCode::ACCEPTED,
                run_view_for(&st, &id, &row),
            ))
        }
        Err(StopError::NotFound) => Err(not_found("run")),
        Err(StopError::Conflict(m)) => Err(ApiError::from(problem(
            StatusCode::CONFLICT,
            "Cannot stop run",
            &m,
        ))),
        Err(StopError::Io(e)) => Err(internal(e)),
    }
}

/// Start a run again with the same parameters (checked again against the
/// current config and permissions). Secrets and uploads aren't stored, so
/// runs that had them have to be started from the form.
async fn retry_run(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    Path(run_id): Path<String>,
) -> ApiResult<Response> {
    let row = visible_run(&st, &id, &run_id)?;
    let (script, perms) = visible_script(&st, &id, &row.script_id)?;
    if !perms.has(Perm::Run) {
        return Err(forbidden("you may view this script but not run it"));
    }
    let params = row.params.as_object().cloned().unwrap_or_default();
    for (k, v) in &params {
        let kind = script.param(k).map(|p| p.kind.type_name());
        if !v.is_null() && matches!(kind, Some("secret" | "file")) {
            return Err(ApiError::from(problem(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Can't retry",
                &format!(
                    "this run had a {} parameter ({k}), which Cue doesn't keep; start it again from the form",
                    kind.unwrap_or_default()
                ),
            )));
        }
    }
    let req = CreateRun {
        script: row.script_id.clone(),
        params,
    };
    let new = start_run(&st, &id, req, Some(format!("retry_of:{}", row.id))).await?;
    Ok(json_resp(StatusCode::CREATED, run_view_for(&st, &id, &new)))
}

async fn stop_run(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    Path(run_id): Path<String>,
) -> ApiResult<Response> {
    stop_impl(st, id, run_id, false).await
}

async fn kill_run(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    Path(run_id): Path<String>,
) -> ApiResult<Response> {
    stop_impl(st, id, run_id, true).await
}

pub(crate) fn require_admin(id: &Identity) -> ApiResult<()> {
    if id.admin() {
        Ok(())
    } else {
        Err(forbidden("admin only"))
    }
}

/// Best-effort audit entry; failures are logged, never fatal.
pub(crate) fn audit(st: &AppState, id: &Identity, action: &str, target: Option<&str>, detail: J) {
    if let Err(e) = st
        .store
        .audit(cue_core::now_ms(), &id.user, action, target, detail)
    {
        crate::warn!("audit write failed: {e}");
    }
}

async fn config_status(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
) -> ApiResult<Response> {
    require_admin(&id)?;
    let loaded = st.loaded();
    ok(json!({
        "scripts": loaded.scripts.len(),
        "errors": loaded.errors,
        "loaded_at": *st.loaded_at.read().unwrap_or_else(|p| p.into_inner()),
    }))
}

// ---------------------------------------------------------------------------
// Streaming
// ---------------------------------------------------------------------------

/// mpsc receiver as a `Stream` (avoids a tokio-stream dependency).
pub(crate) struct RxStream<T>(pub(crate) mpsc::Receiver<T>);

impl<T> futures_core::Stream for RxStream<T> {
    type Item = T;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
        self.0.poll_recv(cx)
    }
}

fn wants_sse(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/event-stream"))
}

#[derive(Deserialize, Default)]
struct OutputQuery {
    from: Option<u64>,
}

async fn run_output(
    State(st): State<Arc<AppState>>,
    Extension(ident): Extension<Identity>,
    Path(id): Path<String>,
    Query(q): Query<OutputQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let row = visible_run(&st, &ident, &id)?;
    if !wants_sse(&headers) {
        let text = tokio::fs::read(row.run_dir.join(spec::LOG))
            .await
            .unwrap_or_default();
        return Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response());
    }
    let from = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .or(q.from)
        .unwrap_or(0);
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(64);
    tokio::spawn(stream_output(st, ident, row, from, tx));
    Ok(Sse::new(RxStream(rx))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response())
}

/// Decodes UTF-8 across frame boundaries, holding back incomplete sequences.
#[derive(Default)]
struct Utf8Carry(Vec<u8>);

impl Utf8Carry {
    fn decode(&mut self, data: &[u8]) -> String {
        self.0.extend_from_slice(data);
        match std::str::from_utf8(&self.0) {
            Ok(s) => {
                let s = s.to_string();
                self.0.clear();
                s
            }
            Err(e) if e.error_len().is_none() => {
                let valid = e.valid_up_to();
                let s = String::from_utf8_lossy(&self.0[..valid]).into_owned();
                self.0.drain(..valid);
                s
            }
            Err(_) => {
                let s = String::from_utf8_lossy(&self.0).into_owned();
                self.0.clear();
                s
            }
        }
    }
}

/// Tail `output.frames` from `from`, then send `end` once the run is terminal.
async fn stream_output(
    st: Arc<AppState>,
    ident: Identity,
    row: RunRow,
    from: u64,
    tx: mpsc::Sender<Result<Event, Infallible>>,
) {
    let path = row.run_dir.join(spec::FRAMES);
    let mut reader = FrameReader::new();
    let mut pos: u64 = 0;
    let mut carry: [Utf8Carry; 4] = Default::default();
    let mut buf = Vec::new();
    loop {
        let terminal = st
            .store
            .get_run(row.id)
            .ok()
            .flatten()
            .filter(|r| r.state.is_terminal());
        // Read whatever is new (also once more after the run became terminal).
        buf.clear();
        if let Ok(mut f) = tokio::fs::File::open(&path).await
            && f.seek(std::io::SeekFrom::Start(pos)).await.is_ok()
        {
            let _ = f.read_to_end(&mut buf).await;
        }
        pos += buf.len() as u64;
        for frame in reader.feed(&buf) {
            let Some(frame) = frame.from_offset(from) else {
                continue;
            };
            let idx = match frame.stream {
                Stream::Stdout => 0,
                Stream::Stderr => 1,
                Stream::Pty => 2,
                Stream::System => 3,
            };
            let text = carry[idx].decode(&frame.data);
            let data = json!({ "s": frame.stream, "t": text, "ts": frame.ts_us }).to_string();
            let ev = Event::default()
                .event("output")
                .id(frame.end().to_string())
                .data(data);
            if tx.send(Ok(ev)).await.is_err() {
                return;
            }
        }
        if let Some(done) = terminal {
            let _ = tx
                .send(Ok(Event::default().event("end").data(
                    with_result(&st, run_view_for(&st, &ident, &done), done.id).to_string(),
                )))
                .await;
            return;
        }
        if buf.is_empty() {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                _ = tx.closed() => return,
            }
        }
    }
}

async fn events(State(st): State<Arc<AppState>>, Extension(id): Extension<Identity>) -> Response {
    let mut sub = st.runner.events.subscribe();
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(64);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                msg = sub.recv() => match msg {
                    Ok(row) => {
                        if !can_view_run(&st, &id, &row) { continue; }
                        let ev = Event::default().event("run").data(run_view_for(&st, &id, &row).to_string());
                        if tx.send(Ok(ev)).await.is_err() { return; }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                },
                _ = tx.closed() => return,
            }
        }
    });
    Sse::new(RxStream(rx))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

/// Add the result card (DESIGN §8.2) to a run view.
fn with_result(st: &AppState, mut v: J, id: RunId) -> J {
    let (result, error) = st.store.run_result(id).unwrap_or_default();
    if let J::Object(m) = &mut v {
        m.insert("result".into(), result.unwrap_or(J::Null));
        m.insert("result_error".into(), json!(error));
    }
    v
}

#[cfg(test)]
#[path = "openapi_tests.rs"]
mod openapi_tests;
