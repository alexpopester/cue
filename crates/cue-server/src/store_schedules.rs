//! User-created schedules and firing state (DESIGN §11.1).

use cue_core::config::OnMissed;
use rusqlite::{OptionalExtension, Row, params};
use serde::Serialize;

use super::{Result, Store};

#[derive(Debug, Clone, Serialize)]
pub struct ScheduleRow {
    pub id: i64,
    /// `None` only in `auth.mode = "none"` (the anonymous admin).
    #[serde(skip)]
    pub owner_id: Option<i64>,
    /// Owner's username (filled on read).
    pub owner: Option<String>,
    pub script_id: String,
    pub name: String,
    pub when_spec: String,
    pub timezone: String,
    pub params: serde_json::Value,
    pub on_missed: OnMissed,
    pub enabled: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateRow {
    pub key: String,
    /// `when|timezone` the state was computed for; a change resets it.
    pub spec: String,
    /// Next firing (ms); `None` once a one-off has fired.
    pub next_at: Option<i64>,
    pub last_fired_at: Option<i64>,
    pub last_run_id: Option<String>,
    pub last_error: Option<String>,
}

const COLS: &str = "s.id, s.owner_id, u.username, s.script_id, s.name, s.when_spec, s.timezone, \
                    s.params, s.on_missed, s.enabled, s.created_at";

fn on_missed_str(o: OnMissed) -> &'static str {
    match o {
        OnMissed::Skip => "skip",
        OnMissed::RunOnce => "run_once",
    }
}

fn schedule_row(r: &Row) -> Result<ScheduleRow> {
    let params: String = r.get(7)?;
    Ok(ScheduleRow {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        owner: r.get(2)?,
        script_id: r.get(3)?,
        name: r.get(4)?,
        when_spec: r.get(5)?,
        timezone: r.get(6)?,
        params: serde_json::from_str(&params).unwrap_or_default(),
        on_missed: if r.get::<_, String>(8)? == "run_once" {
            OnMissed::RunOnce
        } else {
            OnMissed::Skip
        },
        enabled: r.get::<_, i64>(9)? != 0,
        created_at: r.get(10)?,
    })
}

impl Store {
    pub fn create_schedule(&self, s: &ScheduleRow) -> Result<i64> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO schedules (owner_id, script_id, name, when_spec, timezone, params, on_missed, enabled, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                s.owner_id,
                s.script_id,
                s.name,
                s.when_spec,
                s.timezone,
                s.params.to_string(),
                on_missed_str(s.on_missed),
                s.enabled as i64,
                s.created_at
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn schedule(&self, id: i64) -> Result<Option<ScheduleRow>> {
        self.conn()
            .query_row(
                &format!("SELECT {COLS} FROM schedules s LEFT JOIN users u ON u.id = s.owner_id WHERE s.id = ?1"),
                [id],
                schedule_row,
            )
            .optional()
    }

    /// Schedules owned by `owner`, or all of them when `None`.
    pub fn schedules(&self, owner: Option<i64>) -> Result<Vec<ScheduleRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} FROM schedules s LEFT JOIN users u ON u.id = s.owner_id
             WHERE ?1 IS NULL OR s.owner_id = ?1 ORDER BY s.id"
        ))?;
        stmt.query_map([owner], schedule_row)?.collect()
    }

    pub fn set_schedule_enabled(&self, id: i64, enabled: bool) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE schedules SET enabled = ?2 WHERE id = ?1",
            params![id, enabled as i64],
        )?;
        Ok(n > 0)
    }

    pub fn delete_schedule(&self, id: i64) -> Result<bool> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM schedule_state WHERE key = ?1",
            [format!("user:{id}")],
        )?;
        Ok(conn.execute("DELETE FROM schedules WHERE id = ?1", [id])? > 0)
    }

    pub fn schedule_state(&self, key: &str) -> Result<Option<StateRow>> {
        self.conn()
            .query_row(
                "SELECT key, spec, next_at, last_fired_at, last_run_id, last_error FROM schedule_state WHERE key = ?1",
                [key],
                |r| {
                    Ok(StateRow {
                        key: r.get(0)?,
                        spec: r.get(1)?,
                        next_at: r.get(2)?,
                        last_fired_at: r.get(3)?,
                        last_run_id: r.get(4)?,
                        last_error: r.get(5)?,
                    })
                },
            )
            .optional()
    }

    pub fn put_schedule_state(&self, s: &StateRow) -> Result<()> {
        self.conn().execute(
            "INSERT INTO schedule_state (key, spec, next_at, last_fired_at, last_run_id, last_error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (key) DO UPDATE SET spec = ?2, next_at = ?3, last_fired_at = ?4,
                 last_run_id = ?5, last_error = ?6",
            params![s.key, s.spec, s.next_at, s.last_fired_at, s.last_run_id, s.last_error],
        )?;
        Ok(())
    }
}

impl Store {
    pub fn delete_schedule_state_key(&self, key: &str) -> Result<()> {
        self.conn()
            .execute("DELETE FROM schedule_state WHERE key = ?1", [key])?;
        Ok(())
    }
}
