//! Retention (DESIGN §11.4): delete old runs (database rows and run dirs
//! together), expire artifacts earlier than run records, and trim the audit
//! log. Only finished runs are touched. Run dirs are derived from the run id
//! under `runs_dir`, never taken from the database, so a bad row can't make
//! this delete anything else. A limit of 0 disables it.

use std::path::Path;

use cue_core::config::{RetentionConfig, ScriptRetention};
use cue_core::ids::RunId;
use serde::Serialize;

use crate::store::{DbError, Store};

const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PruneReport {
    pub runs: usize,
    pub artifact_dirs: usize,
    pub audit: usize,
}

fn cutoff(now_ms: i64, days: u32) -> Option<i64> {
    (days > 0).then(|| now_ms - i64::from(days) * DAY_MS)
}

fn remove_dir(path: &Path) {
    match std::fs::remove_dir_all(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => crate::warn!("retention: cannot remove {}: {e}", path.display()),
    }
}

/// One retention pass. `overrides` gives a script's own limits (scripts that
/// no longer exist get the defaults).
pub fn prune(
    store: &Store,
    runs_dir: &Path,
    cfg: &RetentionConfig,
    overrides: &dyn Fn(&str) -> ScriptRetention,
    now_ms: i64,
) -> Result<PruneReport, DbError> {
    let mut report = PruneReport::default();
    let dir_of = |id: RunId| runs_dir.join(id.to_string());

    for script in store.scripts_with_finished_runs()? {
        let o = overrides(&script);
        let keep_runs = o.keep_runs.unwrap_or(cfg.keep_runs);
        let keep_days = o.keep_days.unwrap_or(cfg.keep_days);
        let ids = store.prune_candidates(&script, keep_runs, cutoff(now_ms, keep_days))?;
        for id in &ids {
            remove_dir(&dir_of(*id));
        }
        report.runs += store.delete_runs(&ids)?;
    }

    if let Some(c) = cutoff(now_ms, cfg.keep_artifacts_days) {
        for id in store.artifact_prune_candidates(c)? {
            let artifacts = dir_of(id).join(cue_core::spec::ARTIFACTS);
            if artifacts.exists() {
                remove_dir(&artifacts);
                report.artifact_dirs += 1;
            }
            // Uploaded inputs go with the artifacts.
            remove_dir(&dir_of(id).join(cue_core::spec::INPUTS));
            store.mark_artifacts_pruned(id)?;
        }
    }

    if let Some(c) = cutoff(now_ms, cfg.audit_keep_days) {
        report.audit = store.delete_audit_before(c)?;
    }
    Ok(report)
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
