//! Uploads for `file` parameters (DESIGN §6.1). The file is sent first, as
//! the raw request body:
//!
//! `POST /scripts/{id}/uploads?param=<name>&filename=<name>` -> `{id, name, size}`
//!
//! and the run then passes the returned id as the parameter's value. When
//! the run is created the file moves into `<run_dir>/inputs/`, and the
//! template value is that absolute path. No multipart parsing: `curl
//! --data-binary @file` works, and so does `fetch(url, {body: file})`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::extract::{Extension, Path as UrlPath, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use cue_core::access::Perm;
use cue_core::config::Script;
use cue_core::params::Value;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncWriteExt;

use crate::AppState;
use crate::api::{ApiError, ApiResult, audit, forbidden, internal, json_resp, problem};
use crate::auth::Identity;
use crate::store::UploadRow;

/// Unused uploads are deleted after this long.
pub const UPLOAD_TTL_MS: i64 = 24 * 3600 * 1000;
/// Pending (not yet used) uploads per user.
const MAX_PENDING: i64 = 50;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/scripts/{id}/uploads", post(upload))
}

pub fn uploads_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("uploads")
}

#[derive(Deserialize)]
struct UploadQuery {
    param: String,
    #[serde(default)]
    filename: String,
}

fn invalid(detail: &str) -> ApiError {
    ApiError::from(problem(
        StatusCode::UNPROCESSABLE_ENTITY,
        "Invalid upload",
        detail,
    ))
}

fn too_large(max: u64) -> ApiError {
    ApiError::from(problem(
        StatusCode::PAYLOAD_TOO_LARGE,
        "File too large",
        &format!("the limit for this parameter is {}", human_size(max)),
    ))
}

fn human_size(n: u64) -> String {
    match n {
        n if n >= 1 << 30 && n % (1 << 30) == 0 => format!("{} GB", n >> 30),
        n if n >= 1 << 20 && n % (1 << 20) == 0 => format!("{} MB", n >> 20),
        n if n >= 1 << 10 && n % (1 << 10) == 0 => format!("{} KB", n >> 10),
        n => format!("{n} bytes"),
    }
}

/// A file name that is safe to put in a directory: the last path segment,
/// with anything but letters, digits, `.`, `_` and `-` replaced by `_`.
pub fn safe_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut s: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    s = s.trim_start_matches('.').to_string();
    if s.len() > 100 {
        // Keep the extension when shortening.
        let ext = s
            .rfind('.')
            .map(|i| s[i..].to_string())
            .filter(|e| e.len() <= 16)
            .unwrap_or_default();
        s.truncate(100 - ext.len());
        s.push_str(&ext);
    }
    if s.is_empty() { "upload".into() } else { s }
}

fn valid_id(id: &str) -> bool {
    id.len() == 36 && id.starts_with("upl_") && id[4..].bytes().all(|b| b.is_ascii_hexdigit())
}

async fn upload(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    UrlPath(script_id): UrlPath<String>,
    Query(q): Query<UploadQuery>,
    req: Request,
) -> ApiResult<Response> {
    let (script, perms) = crate::api::visible_script(&st, &id, &script_id)?;
    if !perms.has(Perm::Run) {
        return Err(forbidden("you may view this script but not run it"));
    }
    let Some(param) = script.param(&q.param) else {
        return Err(invalid(&format!("unknown parameter {:?}", q.param)));
    };
    let Some((max, accept)) = param.upload_limits() else {
        return Err(invalid(&format!("{:?} is not a file parameter", q.param)));
    };
    let name = safe_name(&q.filename);
    let lower = name.to_ascii_lowercase();
    if !accept.is_empty()
        && !accept
            .iter()
            .any(|a| lower.ends_with(&a.to_ascii_lowercase()))
    {
        return Err(invalid(&format!(
            "{name:?} isn't an accepted file type ({})",
            accept.join(", ")
        )));
    }
    let declared = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > max) {
        return Err(too_large(max));
    }
    if st.store.pending_uploads(&id.user).map_err(internal)? >= MAX_PENDING {
        return Err(ApiError::from(problem(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many uploads",
            "you have too many unused uploads; they expire after a day",
        )));
    }

    let dir = uploads_dir(&st.data_dir);
    tokio::fs::create_dir_all(&dir).await.map_err(internal)?;
    // Private even when the data dir is traversable (os_user).
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).await;
    }
    let upload_id = format!("upl_{}", crate::secret::random_hex(16));
    let part = dir.join(format!("{upload_id}.part"));
    let size = match receive(req, &part, max).await {
        Ok(n) => n,
        Err(e) => {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e);
        }
    };
    tokio::fs::rename(&part, dir.join(&upload_id))
        .await
        .map_err(internal)?;
    let row = UploadRow {
        id: upload_id,
        user: id.user.clone(),
        script_id: script.id.to_string(),
        param: param.name.clone(),
        name,
        size: size as i64,
        created_at: cue_core::now_ms(),
    };
    if let Err(e) = st.store.create_upload(&row) {
        let _ = tokio::fs::remove_file(dir.join(&row.id)).await;
        return Err(internal(e));
    }
    audit(
        &st,
        &id,
        "upload.create",
        Some(&row.id),
        json!({"script": row.script_id, "param": row.param, "name": row.name, "size": row.size}),
    );
    Ok(json_resp(
        StatusCode::CREATED,
        json!({"id": row.id, "name": row.name, "size": row.size}),
    ))
}

/// Stream the body to `path`, refusing more than `max` bytes.
async fn receive(req: Request, path: &Path, max: u64) -> ApiResult<u64> {
    let mut f = tokio::fs::File::create(path).await.map_err(internal)?;
    let mut body = req.into_body();
    let mut n: u64 = 0;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| invalid(&format!("upload interrupted: {e}")))?;
        if let Ok(data) = frame.into_data() {
            n += data.len() as u64;
            if n > max {
                return Err(too_large(max));
            }
            f.write_all(&data).await.map_err(internal)?;
        }
    }
    f.sync_all().await.map_err(internal)?;
    Ok(n)
}

/// Uploads claimed for a run, to move into its `inputs/` directory.
#[derive(Debug, Default)]
pub struct Claimed {
    pub rows: Vec<UploadRow>,
}

impl Claimed {
    /// Put the uploads back (the run wasn't created after all).
    pub fn restore(&self, st: &AppState) {
        for r in &self.rows {
            let _ = st.store.create_upload(r);
        }
    }

    /// `(source, file name)` pairs for the runner.
    pub fn inputs(&self, data_dir: &Path) -> Vec<(PathBuf, String)> {
        let dir = uploads_dir(data_dir);
        self.rows
            .iter()
            .map(|r| (dir.join(&r.id), r.name.clone()))
            .collect()
    }
}

/// Swap each `file` parameter's upload id for the path its file will have
/// in `run_dir`. Fails with field errors if an upload isn't the caller's
/// (or doesn't exist any more).
pub fn claim_inputs(
    st: &AppState,
    user: &str,
    script: &Script,
    values: &mut BTreeMap<String, Value>,
    run_dir: &Path,
) -> Result<Claimed, BTreeMap<String, String>> {
    let mut claimed = Claimed::default();
    let mut errors = BTreeMap::new();
    let mut used = std::collections::BTreeSet::new();
    for p in script.params.iter().filter(|p| p.upload_limits().is_some()) {
        let Some(Value::Str(upload_id)) = values.get(&p.name) else {
            continue;
        };
        let row = if valid_id(upload_id) {
            st.store
                .claim_upload(upload_id, user, script.id.as_str(), &p.name)
                .ok()
                .flatten()
        } else {
            None
        };
        match row {
            Some(mut r) => {
                // Two file parameters with the same file name.
                if !used.insert(r.name.clone()) {
                    r.name = format!("{}-{}", p.name, r.name);
                    used.insert(r.name.clone());
                }
                let path = run_dir.join(cue_core::spec::INPUTS).join(&r.name);
                values.insert(
                    p.name.clone(),
                    Value::Str(path.to_string_lossy().into_owned()),
                );
                claimed.rows.push(r);
            }
            None => {
                errors.insert(
                    p.name.clone(),
                    "upload not found: it may have expired or been used already".to_string(),
                );
            }
        }
    }
    if errors.is_empty() {
        Ok(claimed)
    } else {
        claimed.restore(st);
        Err(errors)
    }
}

/// Delete unused uploads older than [`UPLOAD_TTL_MS`] (hourly, with retention).
pub fn expire(st: &AppState) {
    let before = cue_core::now_ms() - UPLOAD_TTL_MS;
    let dir = uploads_dir(&st.data_dir);
    match st.store.expire_uploads(before) {
        Ok(ids) => {
            for id in ids {
                let _ = std::fs::remove_file(dir.join(id));
            }
        }
        Err(e) => crate::warn!("expiring uploads: {e}"),
    }
    // Interrupted uploads leave `.part` files behind.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 3600);
        for e in entries.flatten() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t < cutoff);
            if old && e.file_name().to_string_lossy().ends_with(".part") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_names() {
        assert_eq!(safe_name("../../my report.TXT"), "my_report.TXT");
        assert_eq!(safe_name("C:\\Users\\x\\a.csv"), "a.csv");
        assert_eq!(safe_name(".hidden"), "hidden");
        assert_eq!(safe_name(""), "upload");
        assert_eq!(safe_name(".."), "upload");
        assert_eq!(safe_name("ünï.txt"), "_n_.txt");
        let long = format!("{}.csv", "a".repeat(300));
        let s = safe_name(&long);
        assert_eq!(s.len(), 100);
        assert!(s.ends_with(".csv"));
    }

    #[test]
    fn ids() {
        assert!(valid_id("upl_0123456789abcdef0123456789abcdef"));
        assert!(!valid_id("upl_0123456789abcdef0123456789abcdeg"));
        assert!(!valid_id("../etc/passwd"));
    }
}
