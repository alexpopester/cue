//! Pending uploads for `file` parameters. The bytes live in
//! `<data_dir>/uploads/<id>`; a run claims (and removes) the row.

use rusqlite::{OptionalExtension, params};
use serde::Serialize;

use super::{Result, Store};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UploadRow {
    pub id: String,
    #[serde(skip)]
    pub user: String,
    #[serde(skip)]
    pub script_id: String,
    #[serde(skip)]
    pub param: String,
    pub name: String,
    pub size: i64,
    pub created_at: i64,
}

impl Store {
    pub fn create_upload(&self, u: &UploadRow) -> Result<()> {
        self.conn().execute(
            "INSERT INTO uploads (id, user, script_id, param, name, size, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![u.id, u.user, u.script_id, u.param, u.name, u.size, u.created_at],
        )?;
        Ok(())
    }

    /// Take the upload if it was made by `user` for this script and
    /// parameter. Atomic, so two runs can't both use it.
    pub fn claim_upload(
        &self,
        id: &str,
        user: &str,
        script_id: &str,
        param: &str,
    ) -> Result<Option<UploadRow>> {
        self.conn()
            .query_row(
                "DELETE FROM uploads WHERE id = ?1 AND user = ?2 AND script_id = ?3 AND param = ?4
                 RETURNING id, user, script_id, param, name, size, created_at",
                params![id, user, script_id, param],
                |r| {
                    Ok(UploadRow {
                        id: r.get(0)?,
                        user: r.get(1)?,
                        script_id: r.get(2)?,
                        param: r.get(3)?,
                        name: r.get(4)?,
                        size: r.get(5)?,
                        created_at: r.get(6)?,
                    })
                },
            )
            .optional()
    }

    pub fn pending_uploads(&self, user: &str) -> Result<i64> {
        self.conn().query_row(
            "SELECT COUNT(*) FROM uploads WHERE user = ?1",
            params![user],
            |r| r.get(0),
        )
    }

    /// Remove uploads created before `before_ms`; returns their ids.
    pub fn expire_uploads(&self, before_ms: i64) -> Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("DELETE FROM uploads WHERE created_at < ?1 RETURNING id")?;
        let ids = stmt
            .query_map(params![before_ms], |r| r.get(0))?
            .collect::<std::result::Result<Vec<String>, _>>()?;
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(id: &str, user: &str, at: i64) -> UploadRow {
        UploadRow {
            id: id.into(),
            user: user.into(),
            script_id: "s".into(),
            param: "f".into(),
            name: "a.txt".into(),
            size: 3,
            created_at: at,
        }
    }

    #[test]
    fn claim_once_and_only_by_owner() {
        let s = Store::open_memory().unwrap();
        s.create_upload(&up("u1", "alice", 10)).unwrap();
        assert_eq!(s.pending_uploads("alice").unwrap(), 1);
        assert!(s.claim_upload("u1", "bob", "s", "f").unwrap().is_none());
        assert!(
            s.claim_upload("u1", "alice", "other", "f")
                .unwrap()
                .is_none()
        );
        assert!(s.claim_upload("u1", "alice", "s", "g").unwrap().is_none());
        assert_eq!(
            s.claim_upload("u1", "alice", "s", "f").unwrap(),
            Some(up("u1", "alice", 10))
        );
        assert!(s.claim_upload("u1", "alice", "s", "f").unwrap().is_none());
    }

    #[test]
    fn expiry() {
        let s = Store::open_memory().unwrap();
        s.create_upload(&up("old", "a", 10)).unwrap();
        s.create_upload(&up("new", "a", 100)).unwrap();
        assert_eq!(s.expire_uploads(50).unwrap(), vec!["old".to_string()]);
        assert_eq!(s.pending_uploads("a").unwrap(), 1);
    }
}
