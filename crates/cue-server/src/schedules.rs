//! The scheduler (DESIGN §11.1). File-defined schedules (trusted config, run
//! as their `run_as` name) and user-created ones (run as their owner, with
//! permissions and parameters re-checked every time they fire). Firing state
//! lives in the database so restarts neither repeat nor lose a firing; a
//! schedule whose time passed while Cue was down is skipped or run once
//! (`on_missed`), never replayed.

use std::sync::Arc;

use cue_core::access::Perm;
use cue_core::config::{AuthMode, OnMissed};
use cue_core::cron::When;
use cue_core::tz::Tz;
use serde_json::{Map, Value as J};

use crate::AppState;
use crate::resolve::render_launch;
use crate::runner::SubmitError;
pub use crate::store::{ScheduleRow, StateRow};

/// A firing within this long of its time is on time; later is "missed".
pub const GRACE_MS: i64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Wait,
    Fire,
    /// Missed while Cue was down and `on_missed = "skip"`.
    Missed,
}

pub fn decide(next_at: i64, now: i64, on_missed: OnMissed) -> Decision {
    if now < next_at {
        Decision::Wait
    } else if now - next_at <= GRACE_MS || on_missed == OnMissed::RunOnce {
        Decision::Fire
    } else {
        Decision::Missed
    }
}

pub fn next_ms(when: &When, tz: &Tz, after_ms: i64) -> Option<i64> {
    when.next_after(after_ms.div_euclid(1000), tz)
        .map(|s| s * 1000)
}

#[derive(Debug, Clone)]
pub enum Who {
    /// File-defined: trusted, recorded as `run_as`.
    File { run_as: String },
    /// User-created: runs as the owner (`None` = anonymous, `none` mode).
    User { id: i64, owner_id: Option<i64> },
}

/// A schedule of either kind, ready to evaluate.
#[derive(Debug, Clone)]
pub struct Entry {
    pub key: String,
    pub who: Who,
    pub script_id: String,
    pub name: String,
    pub when_src: String,
    pub when: When,
    pub timezone: String,
    pub tz: Tz,
    pub params: Map<String, J>,
    pub on_missed: OnMissed,
    pub enabled: bool,
}

impl Entry {
    fn spec(&self) -> String {
        format!("{}|{}", self.when_src, self.timezone)
    }
}

/// All schedules: from the loaded config and from the database.
pub fn entries(st: &AppState) -> Vec<Entry> {
    let mut out = Vec::new();
    for script in st.loaded().scripts.values() {
        for s in &script.schedules {
            out.push(Entry {
                key: format!("file:{}:{}", script.id, s.name),
                who: Who::File {
                    run_as: s.run_as.clone(),
                },
                script_id: script.id.to_string(),
                name: s.name.clone(),
                when_src: s.when_src.clone(),
                when: s.when.clone(),
                timezone: s.timezone.clone(),
                tz: s.tz.clone(),
                params: s.params.clone(),
                on_missed: s.on_missed,
                enabled: s.enabled,
            });
        }
    }
    for row in st.store.schedules(None).unwrap_or_default() {
        let parsed =
            When::parse(&row.when_spec).and_then(|w| Tz::load(&row.timezone).map(|t| (w, t)));
        let Ok((when, tz)) = parsed else {
            crate::warn!("schedule {}: no longer valid; skipping", row.id);
            continue;
        };
        out.push(Entry {
            key: format!("user:{}", row.id),
            who: Who::User {
                id: row.id,
                owner_id: row.owner_id,
            },
            script_id: row.script_id,
            name: row.name,
            when_src: row.when_spec,
            when,
            timezone: row.timezone,
            tz,
            params: row.params.as_object().cloned().unwrap_or_default(),
            on_missed: row.on_missed,
            enabled: row.enabled,
        });
    }
    out
}

/// One scheduler pass at `now_ms`.
pub async fn tick(st: &Arc<AppState>, now_ms: i64) {
    for e in entries(st) {
        if !e.enabled {
            continue;
        }
        let state = st.store.schedule_state(&e.key).ok().flatten();
        let mut state = match state {
            Some(s) if s.spec == e.spec() => s,
            // New, or its timing changed: (re)compute from now.
            prev => {
                let s = StateRow {
                    key: e.key.clone(),
                    spec: e.spec(),
                    next_at: next_ms(&e.when, &e.tz, now_ms),
                    last_fired_at: prev.as_ref().and_then(|p| p.last_fired_at),
                    last_run_id: prev.as_ref().and_then(|p| p.last_run_id.clone()),
                    last_error: None,
                };
                let _ = st.store.put_schedule_state(&s);
                continue;
            }
        };
        let Some(next_at) = state.next_at else {
            continue;
        };
        let decision = decide(next_at, now_ms, e.on_missed);
        if decision == Decision::Wait {
            continue;
        }
        state.next_at = next_ms(&e.when, &e.tz, now_ms);
        if decision == Decision::Fire {
            let (run_id, error) = fire(st, &e).await;
            state.last_fired_at = Some(now_ms);
            state.last_run_id = run_id;
            state.last_error = error;
        } else {
            state.last_error = Some("missed while Cue was not running".into());
        }
        let _ = st.store.put_schedule_state(&state);
        // A one-off that has fired is done.
        if state.next_at.is_none()
            && let Who::User { id, .. } = e.who
        {
            let _ = st.store.set_schedule_enabled(id, false);
        }
    }
}

/// Who a user schedule runs as right now, or why it can't run.
fn owner_for(st: &AppState, e: &Entry, owner_id: Option<i64>) -> Result<String, (String, String)> {
    let Some(uid) = owner_id else {
        return if st.auth.mode() == AuthMode::None {
            Ok("anonymous".into())
        } else {
            Err(("schedule".into(), "the schedule has no owner".into()))
        };
    };
    let u = st.store.user(uid).ok().flatten().ok_or_else(|| {
        (
            "schedule".to_string(),
            "the schedule's owner no longer exists".to_string(),
        )
    })?;
    if u.disabled {
        return Err((
            u.username.clone(),
            format!("owner {} is disabled", u.username),
        ));
    }
    if st.auth.mode() == AuthMode::None {
        return Ok(u.username);
    }
    let access = st.auth.access();
    let principal = access.principal(&u.username, &u.groups);
    let loaded = st.loaded();
    let allowed = loaded.scripts.get(&e.script_id).is_some_and(|s| {
        access
            .script_perms(&principal, s.id.as_str(), &s.tags)
            .has(Perm::Run)
    });
    if allowed {
        Ok(u.username)
    } else {
        Err((
            u.username.clone(),
            format!(
                "{} no longer has permission to run {}",
                u.username, e.script_id
            ),
        ))
    }
}

/// Start the run, or record a skipped run with the reason.
/// Returns (run id, error).
async fn fire(st: &Arc<AppState>, e: &Entry) -> (Option<String>, Option<String>) {
    let trigger = format!("schedule:{}", e.key);
    let loaded = st.loaded();
    let script = loaded.scripts.get(&e.script_id).cloned();
    let script_name = script
        .as_ref()
        .map(|s| s.name.clone())
        .unwrap_or_else(|| e.script_id.clone());
    let user = match &e.who {
        Who::File { run_as } => Ok::<String, (String, String)>(run_as.clone()),
        Who::User { owner_id, .. } => owner_for(st, e, *owner_id),
    };

    let outcome: Result<String, (String, String)> = async {
        let user = user?;
        let Some(script) = script else {
            return Err((user, format!("script {} no longer exists", e.script_id)));
        };
        let res = st.resolver.resolve(&script, &e.params).await;
        if !res.errors.is_empty() {
            let detail: Vec<String> = res
                .errors
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect();
            return Err((
                user,
                format!("parameters are no longer valid: {}", detail.join("; ")),
            ));
        }
        let launch = render_launch(&script, &res.values).map_err(|m| (user.clone(), m))?;
        match st
            .runner
            .submit(&script, launch, &user, &trigger, &loaded)
            .await
        {
            Ok(row) => Ok(row.id.to_string()),
            Err(
                SubmitError::LimitReached(m) | SubmitError::LowDisk(m) | SubmitError::OsUser(m),
            ) => Err((user, m)),
            Err(SubmitError::Io(m)) => Err((user, format!("could not start: {m}"))),
        }
    }
    .await;

    match outcome {
        Ok(id) => {
            crate::info!("schedule {} started run {id}", e.key);
            (Some(id), None)
        }
        Err((user, reason)) => {
            crate::warn!("schedule {} skipped: {reason}", e.key);
            let row = st.runner.record_skipped(
                &e.script_id,
                &script_name,
                &user,
                &trigger,
                J::Object(e.params.clone()),
                &reason,
            );
            (row.ok().map(|r| r.id.to_string()), Some(reason))
        }
    }
}

#[cfg(test)]
#[path = "schedules_tests.rs"]
mod tests;
