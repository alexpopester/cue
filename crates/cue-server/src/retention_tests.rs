use super::*;
use cue_core::config::{RetentionConfig, ScriptRetention};
use cue_core::ids::RunId;
use cue_core::run::RunState;

use crate::store::{RunRow, Store};

const DAY: i64 = 86_400_000;

struct Fixture {
    store: Store,
    runs_dir: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let runs_dir = std::env::temp_dir().join(format!("cue-retention-{}", RunId::new()));
        std::fs::create_dir_all(&runs_dir).unwrap();
        Fixture {
            store: Store::open_memory().unwrap(),
            runs_dir,
        }
    }

    /// A run of `script` that ended `age_days` ago, with a run dir and an artifact.
    fn run(&self, script: &str, state: RunState, age_days: i64, now: i64) -> RunId {
        let id = RunId::new();
        let dir = self.runs_dir.join(id.to_string());
        std::fs::create_dir_all(dir.join("artifacts")).unwrap();
        std::fs::write(dir.join("output.log"), "out").unwrap();
        std::fs::write(dir.join("artifacts/report.txt"), "r").unwrap();
        let ended = now - age_days * DAY;
        self.store
            .insert_run(&RunRow {
                id,
                script_id: script.into(),
                script_name: script.into(),
                config_hash: "h".into(),
                state,
                trigger: "manual".into(),
                user: "u".into(),
                concurrency_key: None,
                params: serde_json::json!({}),
                display_argv: vec![],
                run_dir: dir,
                created_at: ended - 1000,
                started_at: Some(ended - 1000),
                ended_at: state.is_terminal().then_some(ended),
                exit_code: None,
                signal: None,
                truncated: false,
                error: None,
            })
            .unwrap();
        id
    }

    fn exists(&self, id: RunId) -> bool {
        self.store.get_run(id).unwrap().is_some()
    }

    fn dir(&self, id: RunId) -> std::path::PathBuf {
        self.runs_dir.join(id.to_string())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.runs_dir);
    }
}

fn policy(keep_days: u32, keep_runs: u32) -> RetentionConfig {
    RetentionConfig {
        keep_days,
        keep_runs,
        keep_artifacts_days: 0,
        audit_keep_days: 0,
    }
}

#[test]
fn keeps_the_newest_n_per_script() {
    let f = Fixture::new();
    let now = 1_000 * DAY;
    let old: Vec<RunId> = (0..3)
        .map(|_| f.run("a", RunState::Succeeded, 1, now))
        .collect();
    let new: Vec<RunId> = (0..2)
        .map(|_| f.run("a", RunState::Failed, 1, now))
        .collect();
    let other = f.run("b", RunState::Succeeded, 1, now);
    let r = prune(
        &f.store,
        &f.runs_dir,
        &policy(0, 2),
        &|_| ScriptRetention::default(),
        now,
    )
    .unwrap();
    assert_eq!(r.runs, 3);
    for id in &old {
        assert!(
            !f.exists(*id) && !f.dir(*id).exists(),
            "old run {id} removed with its dir"
        );
    }
    for id in new.iter().chain([&other]) {
        assert!(f.exists(*id) && f.dir(*id).exists());
    }
}

#[test]
fn age_limit_and_per_script_overrides() {
    let f = Fixture::new();
    let now = 1_000 * DAY;
    let stale = f.run("a", RunState::Succeeded, 40, now);
    let fresh = f.run("a", RunState::Succeeded, 5, now);
    let keep_long = f.run("audit-me", RunState::Succeeded, 40, now);
    let overrides = |id: &str| {
        if id == "audit-me" {
            ScriptRetention {
                keep_days: Some(365),
                keep_runs: None,
            }
        } else {
            ScriptRetention::default()
        }
    };
    prune(&f.store, &f.runs_dir, &policy(30, 0), &overrides, now).unwrap();
    assert!(!f.exists(stale));
    assert!(f.exists(fresh));
    assert!(f.exists(keep_long), "script override keeps it for a year");
}

#[test]
fn active_runs_are_never_pruned() {
    let f = Fixture::new();
    let now = 1_000 * DAY;
    let running = f.run("a", RunState::Running, 400, now);
    let queued = f.run("a", RunState::Queued, 400, now);
    prune(
        &f.store,
        &f.runs_dir,
        &policy(1, 1),
        &|_| ScriptRetention::default(),
        now,
    )
    .unwrap();
    assert!(f.exists(running) && f.exists(queued));
}

#[test]
fn artifacts_expire_before_the_run_record() {
    let f = Fixture::new();
    let now = 1_000 * DAY;
    let old = f.run("a", RunState::Succeeded, 10, now);
    let new = f.run("a", RunState::Succeeded, 1, now);
    let cfg = RetentionConfig {
        keep_artifacts_days: 7,
        ..policy(0, 0)
    };
    let r = prune(
        &f.store,
        &f.runs_dir,
        &cfg,
        &|_| ScriptRetention::default(),
        now,
    )
    .unwrap();
    assert_eq!(r.artifact_dirs, 1);
    assert!(f.exists(old), "run record stays");
    assert!(f.dir(old).join("output.log").exists(), "output stays");
    assert!(
        !f.dir(old).join("artifacts/report.txt").exists(),
        "artifacts gone"
    );
    assert!(f.dir(new).join("artifacts/report.txt").exists());
    // Idempotent.
    let again = prune(
        &f.store,
        &f.runs_dir,
        &cfg,
        &|_| ScriptRetention::default(),
        now,
    )
    .unwrap();
    assert_eq!(again.artifact_dirs, 0);
}

#[test]
fn audit_events_expire() {
    let f = Fixture::new();
    let now = 1_000 * DAY;
    f.store
        .audit(now - 400 * DAY, "u", "login", None, serde_json::json!({}))
        .unwrap();
    f.store
        .audit(now - DAY, "u", "login", None, serde_json::json!({}))
        .unwrap();
    let cfg = RetentionConfig {
        audit_keep_days: 365,
        ..policy(0, 0)
    };
    let r = prune(
        &f.store,
        &f.runs_dir,
        &cfg,
        &|_| ScriptRetention::default(),
        now,
    )
    .unwrap();
    assert_eq!(r.audit, 1);
    assert_eq!(f.store.list_audit(10, None).unwrap().items.len(), 1);
}

#[test]
fn only_deletes_inside_the_runs_dir() {
    // A run row whose run_dir points elsewhere must not cause that path to be
    // deleted: the dir is derived from the run id, never trusted from the row.
    let f = Fixture::new();
    let now = 1_000 * DAY;
    let outside = std::env::temp_dir().join(format!("cue-outside-{}", RunId::new()));
    std::fs::create_dir_all(&outside).unwrap();
    let id = f.run("a", RunState::Succeeded, 400, now);
    f.store.set_run_dir_for_test(id, &outside);
    prune(
        &f.store,
        &f.runs_dir,
        &policy(1, 0),
        &|_| ScriptRetention::default(),
        now,
    )
    .unwrap();
    assert!(!f.exists(id));
    assert!(
        outside.exists(),
        "path from the database row was not touched"
    );
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn zero_disables_a_limit() {
    let f = Fixture::new();
    let now = 1_000 * DAY;
    let ids: Vec<RunId> = (0..5)
        .map(|_| f.run("a", RunState::Succeeded, 900, now))
        .collect();
    let r = prune(
        &f.store,
        &f.runs_dir,
        &policy(0, 0),
        &|_| ScriptRetention::default(),
        now,
    )
    .unwrap();
    assert_eq!(r.runs, 0);
    assert!(ids.iter().all(|i| f.exists(*i)));
}
