//! SQLite storage (DESIGN §9). One connection behind a mutex: queries are
//! short and SQLite serialises writes anyway. All SQL lives in this file.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use cue_core::ids::RunId;
use cue_core::run::RunState;
use cue_core::spec::ExitInfo;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;

const MIGRATIONS: &[&str] = &[r#"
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
"#];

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
    pub cursor: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

pub struct Store {
    conn: Mutex<Connection>,
}

type Result<T> = std::result::Result<T, rusqlite::Error>;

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

    fn init(conn: Connection) -> Result<Self> {
        let version: usize = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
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
