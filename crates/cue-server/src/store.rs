//! SQLite storage (DESIGN §9). One connection behind a mutex: queries are
//! short and SQLite serialises writes anyway. All SQL lives in this file.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use cue_core::ids::RunId;
use cue_core::run::RunState;
use cue_core::spec::ExitInfo;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;

const MIGRATIONS: &[&str] = &[
    r#"
CREATE TABLE runs (
    id              TEXT PRIMARY KEY,
    script_id       TEXT NOT NULL,
    script_name     TEXT NOT NULL,
    config_hash     TEXT NOT NULL,
    state           TEXT NOT NULL,
    trigger         TEXT NOT NULL,
    user            TEXT NOT NULL,
    concurrency_key TEXT,
    params          TEXT NOT NULL,
    display_argv    TEXT NOT NULL,
    run_dir         TEXT NOT NULL,
    created_at      INTEGER NOT NULL,
    started_at      INTEGER,
    ended_at        INTEGER,
    exit_code       INTEGER,
    signal          INTEGER,
    truncated       INTEGER NOT NULL DEFAULT 0,
    error           TEXT
);
CREATE INDEX runs_script ON runs (script_id, id);
CREATE INDEX runs_state ON runs (state, id);
"#,
    r#"
CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    username      TEXT NOT NULL UNIQUE,
    kind          TEXT NOT NULL,
    display_name  TEXT,
    password_hash TEXT,
    disabled      INTEGER NOT NULL DEFAULT 0,
    groups        TEXT NOT NULL DEFAULT '[]',
    created_at    INTEGER NOT NULL,
    last_login_at INTEGER
);
CREATE TABLE sessions (
    id_hash      TEXT PRIMARY KEY,
    public_id    TEXT NOT NULL,
    user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    csrf         TEXT NOT NULL,
    created_at   INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL,
    expires_at   INTEGER NOT NULL,
    ip           TEXT,
    user_agent   TEXT
);
CREATE INDEX sessions_user ON sessions (user_id);
CREATE TABLE api_tokens (
    id           TEXT PRIMARY KEY,
    kind         TEXT NOT NULL,
    owner_id     INTEGER REFERENCES users (id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    hash         TEXT NOT NULL UNIQUE,
    scope        TEXT,
    created_at   INTEGER NOT NULL,
    expires_at   INTEGER,
    last_used_at INTEGER,
    revoked_at   INTEGER
);
CREATE TABLE audit_events (
    id     INTEGER PRIMARY KEY AUTOINCREMENT,
    at     INTEGER NOT NULL,
    actor  TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT,
    detail TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX runs_user ON runs (user, id);
"#,
    r#"
-- OIDC sessions keep the ID token as the id_token_hint for IdP logout.
ALTER TABLE sessions ADD COLUMN id_token TEXT;
"#,
    r#"
-- Retention: artifacts expire before the run record (DESIGN §11.4).
ALTER TABLE runs ADD COLUMN artifacts_pruned INTEGER NOT NULL DEFAULT 0;
"#,
    r#"
-- Result cards (DESIGN §8.2): validated JSON, or why it was rejected.
ALTER TABLE runs ADD COLUMN result TEXT;
ALTER TABLE runs ADD COLUMN result_error TEXT;
"#,
    r#"
-- Schedules (DESIGN §11.1): user-created ones, and firing state for both
-- user and file-defined schedules (keyed "user:<id>" / "file:<script>:<name>").
CREATE TABLE schedules (
    id         INTEGER PRIMARY KEY,
    owner_id   INTEGER REFERENCES users (id) ON DELETE CASCADE,
    script_id  TEXT NOT NULL,
    name       TEXT NOT NULL,
    when_spec  TEXT NOT NULL,
    timezone   TEXT NOT NULL,
    params     TEXT NOT NULL,
    on_missed  TEXT NOT NULL,
    enabled    INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL
);
CREATE TABLE schedule_state (
    key           TEXT PRIMARY KEY,
    spec          TEXT NOT NULL,
    next_at       INTEGER,
    last_fired_at INTEGER,
    last_run_id   TEXT,
    last_error    TEXT
);
"#,
    r#"
-- Personal notification subscriptions (DESIGN §11.2).
CREATE TABLE subscriptions (
    id         INTEGER PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    script_id  TEXT NOT NULL,
    events     TEXT NOT NULL,
    kind       TEXT NOT NULL,
    url        TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX subscriptions_script ON subscriptions (script_id);
"#,
    r#"
-- Files uploaded for `file` parameters, waiting to be used by a run.
CREATE TABLE uploads (
    id         TEXT PRIMARY KEY,
    user       TEXT NOT NULL,
    script_id  TEXT NOT NULL,
    param      TEXT NOT NULL,
    name       TEXT NOT NULL,
    size       INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX uploads_user ON uploads (user);
"#,
    r#"
-- Idempotency-Key on POST /runs: one run per (owner, key) for 24 hours.
CREATE TABLE idempotency (
    owner        TEXT NOT NULL,
    key          TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    run_id       TEXT,
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (owner, key)
);
"#,
];

#[path = "store_schedules.rs"]
mod schedules;
pub use schedules::*;

#[path = "store_subscriptions.rs"]
mod subscriptions;
pub use subscriptions::*;

#[path = "store_uploads.rs"]
mod uploads;
pub use uploads::*;

#[path = "store_idempotency.rs"]
mod idempotency;
pub use idempotency::*;

#[derive(Debug, Clone, Serialize)]
pub struct RunRow {
    pub id: RunId,
    pub script_id: String,
    pub script_name: String,
    pub config_hash: String,
    pub state: RunState,
    pub trigger: String,
    pub user: String,
    pub concurrency_key: Option<String>,
    /// Submitted values with secrets replaced by a marker.
    pub params: serde_json::Value,
    pub display_argv: Vec<String>,
    #[serde(skip)]
    pub run_dir: PathBuf,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub truncated: bool,
    pub error: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct RunFilter {
    pub script: Option<String>,
    pub state: Option<RunState>,
    /// Case-insensitive substring of script name or user.
    pub q: Option<String>,
    /// Exact user.
    pub user: Option<String>,
    /// Trigger, or its kind: `schedule` matches `schedule:…`.
    pub trigger: Option<String>,
    /// Created at or after / before (ms since the epoch).
    pub since: Option<i64>,
    pub until: Option<i64>,
    /// The result card's `status`.
    pub result_status: Option<String>,
    /// Restrict to what the caller may see; `None` means everything (admin).
    pub visible: Option<Visibility>,
    pub cursor: Option<String>,
    pub limit: usize,
}

/// Runs the caller may see: every run of `all_scripts`, and their own runs
/// of `own_scripts`.
#[derive(Debug, Default, Clone)]
pub struct Visibility {
    pub all_scripts: Vec<String>,
    pub own_scripts: Vec<String>,
    pub user: String,
}

#[derive(Debug, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

pub struct Store {
    conn: Mutex<Connection>,
}

/// Database error type (re-exported so the CLI needs no rusqlite dependency).
pub type DbError = rusqlite::Error;
type Result<T> = std::result::Result<T, DbError>;

fn state_str(s: RunState) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

fn parse_state(s: &str) -> RunState {
    serde_json::from_value(serde_json::Value::String(s.into())).unwrap_or(RunState::Lost)
}

const COLUMNS: &str = "id, script_id, script_name, config_hash, state, trigger, user, concurrency_key, params, \
    display_argv, run_dir, created_at, started_at, ended_at, exit_code, signal, truncated, error";

fn from_row(r: &Row) -> Result<RunRow> {
    let id: String = r.get(0)?;
    let params: String = r.get(8)?;
    let argv: String = r.get(9)?;
    let run_dir: String = r.get(10)?;
    Ok(RunRow {
        id: id
            .parse()
            .map_err(|e: String| rusqlite::Error::InvalidColumnName(e))?,
        script_id: r.get(1)?,
        script_name: r.get(2)?,
        config_hash: r.get(3)?,
        state: parse_state(&r.get::<_, String>(4)?),
        trigger: r.get(5)?,
        user: r.get(6)?,
        concurrency_key: r.get(7)?,
        params: serde_json::from_str(&params).unwrap_or_default(),
        display_argv: serde_json::from_str(&argv).unwrap_or_default(),
        run_dir: PathBuf::from(run_dir),
        created_at: r.get(11)?,
        started_at: r.get(12)?,
        ended_at: r.get(13)?,
        exit_code: r.get(14)?,
        signal: r.get(15)?,
        truncated: r.get::<_, i64>(16)? != 0,
        error: r.get(17)?,
    })
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Self::init(conn)
    }

    pub fn open_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    /// A consistent copy of the whole database at `dest` (SQLite `VACUUM
    /// INTO`): safe while the server is running. Fails if `dest` exists.
    pub fn backup_to(&self, dest: &Path) -> Result<()> {
        self.conn()
            .execute("VACUUM INTO ?1", [dest.to_string_lossy()])?;
        Ok(())
    }

    /// Readiness: take the write lock and let go (proves the database
    /// file and its journal are writable without changing anything).
    pub fn check_writable(&self) -> Result<()> {
        self.conn().execute_batch("BEGIN IMMEDIATE; ROLLBACK;")?;
        Ok(())
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let version = usize::try_from(version).unwrap_or(0);
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version) {
            conn.execute_batch(&format!(
                "BEGIN; {sql}; PRAGMA user_version = {}; COMMIT;",
                i + 1
            ))?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn insert_run(&self, r: &RunRow) -> Result<()> {
        self.conn().execute(
            &format!("INSERT INTO runs ({COLUMNS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)"),
            params![
                r.id.to_string(),
                r.script_id,
                r.script_name,
                r.config_hash,
                state_str(r.state),
                r.trigger,
                r.user,
                r.concurrency_key,
                r.params.to_string(),
                serde_json::to_string(&r.display_argv).unwrap_or_default(),
                r.run_dir.to_string_lossy(),
                r.created_at,
                r.started_at,
                r.ended_at,
                r.exit_code,
                r.signal,
                r.truncated as i64,
                r.error,
            ],
        )?;
        Ok(())
    }

    pub fn get_run(&self, id: RunId) -> Result<Option<RunRow>> {
        self.conn()
            .query_row(
                &format!("SELECT {COLUMNS} FROM runs WHERE id = ?1"),
                [id.to_string()],
                from_row,
            )
            .optional()
    }

    pub fn mark_running(&self, id: RunId, started_at: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE runs SET state = 'running', started_at = ?2 WHERE id = ?1 AND state IN ('queued', 'starting')",
            params![id.to_string(), started_at],
        )?;
        Ok(())
    }

    /// Record a terminal state. Returns false if the run was already terminal.
    pub fn finish_run(&self, id: RunId, e: &ExitInfo) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE runs SET state = ?2, exit_code = ?3, signal = ?4, started_at = COALESCE(?5, started_at), \
             ended_at = ?6, truncated = ?7, error = ?8 \
             WHERE id = ?1 AND state IN ('pending', 'queued', 'starting', 'running')",
            params![
                id.to_string(),
                state_str(e.state),
                e.exit_code,
                e.signal,
                (e.started_at > 0).then_some(e.started_at),
                e.ended_at,
                e.truncated as i64,
                e.error,
            ],
        )?;
        Ok(n > 0)
    }

    /// Runs in a state, oldest first (FIFO for the queue).
    pub fn runs_in_state(&self, state: RunState) -> Result<Vec<RunRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM runs WHERE state = ?1 ORDER BY id ASC"
        ))?;
        stmt.query_map([state_str(state)], from_row)?.collect()
    }

    /// Newest first; the cursor is the last id of the previous page.
    pub fn list_runs(&self, f: &RunFilter) -> Result<Page<RunRow>> {
        let limit = f.limit.clamp(1, 200);
        let mut sql = format!("SELECT {COLUMNS} FROM runs WHERE 1=1");
        let mut args: Vec<String> = Vec::new();
        if let Some(c) = &f.cursor {
            args.push(c.clone());
            sql += &format!(" AND id < ?{}", args.len());
        }
        if let Some(s) = &f.script {
            args.push(s.clone());
            sql += &format!(" AND script_id = ?{}", args.len());
        }
        if let Some(s) = f.state {
            args.push(state_str(s));
            sql += &format!(" AND state = ?{}", args.len());
        }
        if let Some(q) = &f.q {
            args.push(format!("%{}%", q.to_lowercase()));
            sql += &format!(
                " AND (lower(script_name) LIKE ?{0} OR lower(user) LIKE ?{0})",
                args.len()
            );
        }
        if let Some(u) = &f.user {
            args.push(u.clone());
            sql += &format!(" AND user = ?{}", args.len());
        }
        if let Some(t) = &f.trigger {
            args.push(t.clone());
            sql += &format!(
                " AND (trigger = ?{0} OR trigger LIKE ?{0} || ':%')",
                args.len()
            );
        }
        if let Some(t) = f.since {
            args.push(t.to_string());
            sql += &format!(" AND created_at >= CAST(?{} AS INTEGER)", args.len());
        }
        if let Some(t) = f.until {
            args.push(t.to_string());
            sql += &format!(" AND created_at < CAST(?{} AS INTEGER)", args.len());
        }
        if let Some(r) = &f.result_status {
            args.push(r.clone());
            sql += &format!(" AND json_extract(result, '$.status') = ?{}", args.len());
        }
        if let Some(v) = &f.visible {
            let list = |ids: &[String], args: &mut Vec<String>| -> String {
                let marks: Vec<String> = ids
                    .iter()
                    .map(|id| {
                        args.push(id.clone());
                        format!("?{}", args.len())
                    })
                    .collect();
                marks.join(",")
            };
            let all = list(&v.all_scripts, &mut args);
            let own = list(&v.own_scripts, &mut args);
            args.push(v.user.clone());
            sql += &format!(
                " AND (script_id IN ({all}) OR (script_id IN ({own}) AND user = ?{}))",
                args.len()
            );
        }
        sql += &format!(" ORDER BY id DESC LIMIT {}", limit + 1);
        let conn = self.conn();
        let mut stmt = conn.prepare(&sql)?;
        let mut items: Vec<RunRow> = stmt
            .query_map(rusqlite::params_from_iter(args.iter()), from_row)?
            .collect::<Result<_>>()?;
        let next_cursor = if items.len() > limit {
            items.truncate(limit);
            items.last().map(|r| r.id.to_string())
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;

#[path = "store_auth.rs"]
mod auth;
pub use auth::*;

/// SQL list of terminal states (DESIGN §7.1).
const TERMINAL: &str =
    "('succeeded','failed','stopped','killed','timed_out','lost','cancelled','skipped')";

fn run_ids(rows: Vec<String>) -> Vec<RunId> {
    rows.iter().filter_map(|s| s.parse().ok()).collect()
}

/// Retention queries (DESIGN §11.4). Only terminal runs are ever candidates.
impl Store {
    /// Scripts that have finished runs (including scripts no longer in config).
    pub fn scripts_with_finished_runs(&self) -> Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT DISTINCT script_id FROM runs WHERE state IN {TERMINAL} ORDER BY script_id"
        ))?;
        stmt.query_map([], |r| r.get(0))?.collect()
    }

    /// Finished runs of `script` beyond the newest `keep_runs` (0 = no count
    /// limit) or that ended before `cutoff_ms` (`None` = no age limit).
    pub fn prune_candidates(
        &self,
        script: &str,
        keep_runs: u32,
        cutoff_ms: Option<i64>,
    ) -> Result<Vec<RunId>> {
        let keep = if keep_runs == 0 {
            -1
        } else {
            i64::from(keep_runs)
        };
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT id FROM runs WHERE script_id = ?1 AND state IN {TERMINAL} AND (
                 (?2 >= 0 AND id NOT IN (SELECT id FROM runs WHERE script_id = ?1 AND state IN {TERMINAL}
                                          ORDER BY id DESC LIMIT max(?2, 0)))
              OR (?3 IS NOT NULL AND COALESCE(ended_at, created_at) < ?3))"
        ))?;
        let rows = stmt
            .query_map(params![script, keep, cutoff_ms], |r| r.get(0))?
            .collect::<Result<Vec<String>>>()?;
        Ok(run_ids(rows))
    }

    pub fn delete_runs(&self, ids: &[RunId]) -> Result<usize> {
        let conn = self.conn();
        let mut n = 0;
        for id in ids {
            n += conn.execute("DELETE FROM runs WHERE id = ?1", [id.to_string()])?;
        }
        Ok(n)
    }

    /// Finished runs whose artifacts are due for deletion.
    pub fn artifact_prune_candidates(&self, cutoff_ms: i64) -> Result<Vec<RunId>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT id FROM runs WHERE state IN {TERMINAL} AND artifacts_pruned = 0
             AND COALESCE(ended_at, created_at) < ?1"
        ))?;
        let rows = stmt
            .query_map([cutoff_ms], |r| r.get(0))?
            .collect::<Result<Vec<String>>>()?;
        Ok(run_ids(rows))
    }

    pub fn mark_artifacts_pruned(&self, id: RunId) -> Result<()> {
        self.conn().execute(
            "UPDATE runs SET artifacts_pruned = 1 WHERE id = ?1",
            [id.to_string()],
        )?;
        Ok(())
    }

    pub fn delete_audit_before(&self, ts: i64) -> Result<usize> {
        self.conn()
            .execute("DELETE FROM audit_events WHERE at < ?1", [ts])
    }

    #[cfg(test)]
    pub fn set_run_dir_for_test(&self, id: RunId, dir: &Path) {
        self.conn()
            .execute(
                "UPDATE runs SET run_dir = ?2 WHERE id = ?1",
                params![id.to_string(), dir.to_string_lossy()],
            )
            .unwrap();
    }
}

impl Store {
    pub fn count_runs(&self) -> Result<i64> {
        self.conn()
            .query_row("SELECT count(*) FROM runs", [], |r| r.get(0))
    }
}

/// Result cards (DESIGN §8.2).
impl Store {
    pub fn set_result(
        &self,
        id: RunId,
        result: Option<&serde_json::Value>,
        error: Option<&str>,
    ) -> Result<()> {
        self.conn().execute(
            "UPDATE runs SET result = ?2, result_error = ?3 WHERE id = ?1",
            params![id.to_string(), result.map(|r| r.to_string()), error],
        )?;
        Ok(())
    }

    /// (result, result_error) for a run.
    pub fn run_result(&self, id: RunId) -> Result<(Option<serde_json::Value>, Option<String>)> {
        self.conn()
            .query_row(
                "SELECT result, result_error FROM runs WHERE id = ?1",
                [id.to_string()],
                |r| {
                    let res: Option<String> = r.get(0)?;
                    Ok((res.and_then(|s| serde_json::from_str(&s).ok()), r.get(1)?))
                },
            )
            .optional()
            .map(Option::unwrap_or_default)
    }
}
