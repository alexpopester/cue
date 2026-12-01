//! `Idempotency-Key` records for `POST /runs`.

use rusqlite::params;

use super::{Result, Store};

/// What an earlier request with the same key left behind.
#[derive(Debug, PartialEq, Eq)]
pub enum Reservation {
    /// First use of the key: it is now reserved for this request.
    New,
    /// The key was used for this same request, which created this run.
    Done(String),
    /// The same request is still being processed.
    InProgress,
    /// The key was used for a different request.
    Mismatch,
}

impl Store {
    /// Reserve `key` for `owner`, or report what it was used for.
    pub fn reserve_idempotency(&self, owner: &str, key: &str, hash: &str) -> Result<Reservation> {
        let conn = self.conn();
        let inserted = conn.execute(
            "INSERT INTO idempotency (owner, key, request_hash, run_id, created_at)
             VALUES (?1, ?2, ?3, NULL, ?4) ON CONFLICT DO NOTHING",
            params![owner, key, hash, cue_core::now_ms()],
        )?;
        if inserted == 1 {
            return Ok(Reservation::New);
        }
        let (stored, run): (String, Option<String>) = conn.query_row(
            "SELECT request_hash, run_id FROM idempotency WHERE owner = ?1 AND key = ?2",
            params![owner, key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(match (stored == hash, run) {
            (false, _) => Reservation::Mismatch,
            (true, Some(id)) => Reservation::Done(id),
            (true, None) => Reservation::InProgress,
        })
    }

    pub fn complete_idempotency(&self, owner: &str, key: &str, run_id: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE idempotency SET run_id = ?3 WHERE owner = ?1 AND key = ?2",
            params![owner, key, run_id],
        )?;
        Ok(())
    }

    /// The request failed: a retry with the same key may try again.
    pub fn release_idempotency(&self, owner: &str, key: &str) -> Result<()> {
        self.conn().execute(
            "DELETE FROM idempotency WHERE owner = ?1 AND key = ?2 AND run_id IS NULL",
            params![owner, key],
        )?;
        Ok(())
    }

    pub fn expire_idempotency(&self, before_ms: i64) -> Result<usize> {
        self.conn().execute(
            "DELETE FROM idempotency WHERE created_at < ?1",
            params![before_ms],
        )
    }

    #[cfg(test)]
    fn idempotency_run(&self, owner: &str, key: &str) -> Result<Option<Option<String>>> {
        use rusqlite::OptionalExtension;
        self.conn()
            .query_row(
                "SELECT run_id FROM idempotency WHERE owner = ?1 AND key = ?2",
                params![owner, key],
                |r| r.get(0),
            )
            .optional()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle() {
        let s = Store::open_memory().unwrap();
        assert_eq!(
            s.reserve_idempotency("alice", "k", "h1").unwrap(),
            Reservation::New
        );
        assert_eq!(
            s.reserve_idempotency("alice", "k", "h1").unwrap(),
            Reservation::InProgress
        );
        assert_eq!(
            s.reserve_idempotency("alice", "k", "h2").unwrap(),
            Reservation::Mismatch
        );
        // Keys are per owner.
        assert_eq!(
            s.reserve_idempotency("bob", "k", "h2").unwrap(),
            Reservation::New
        );
        s.complete_idempotency("alice", "k", "run1").unwrap();
        assert_eq!(
            s.reserve_idempotency("alice", "k", "h1").unwrap(),
            Reservation::Done("run1".into())
        );
        // Releasing only drops unfinished reservations.
        s.release_idempotency("alice", "k").unwrap();
        assert_eq!(
            s.idempotency_run("alice", "k").unwrap(),
            Some(Some("run1".into()))
        );
        s.release_idempotency("bob", "k").unwrap();
        assert_eq!(s.idempotency_run("bob", "k").unwrap(), None);
        assert_eq!(s.expire_idempotency(i64::MAX).unwrap(), 1);
    }
}
