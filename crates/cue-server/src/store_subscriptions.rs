//! Personal notification subscriptions (DESIGN §11.2).

use cue_core::config::ChannelKind;
use rusqlite::{Row, params};
use serde::Serialize;

use super::{Result, Store};

#[derive(Debug, Clone, Serialize)]
pub struct SubscriptionRow {
    pub id: i64,
    #[serde(skip)]
    pub user_id: i64,
    /// Subscriber's username (filled on read).
    pub user: String,
    #[serde(skip)]
    pub user_disabled: bool,
    #[serde(skip)]
    pub user_groups: Vec<String>,
    pub script_id: String,
    pub events: Vec<String>,
    /// `ntfy` or `webhook`.
    pub kind: String,
    pub url: String,
    pub created_at: i64,
}

impl SubscriptionRow {
    pub fn channel_kind(&self) -> ChannelKind {
        if self.kind == "webhook" {
            ChannelKind::Webhook
        } else {
            ChannelKind::Ntfy
        }
    }
}

const COLS: &str = "s.id, s.user_id, u.username, u.disabled, u.groups, s.script_id, s.events, s.kind, s.url, s.created_at";

fn row(r: &Row) -> Result<SubscriptionRow> {
    let groups: String = r.get(4)?;
    let events: String = r.get(6)?;
    Ok(SubscriptionRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        user: r.get(2)?,
        user_disabled: r.get::<_, i64>(3)? != 0,
        user_groups: serde_json::from_str(&groups).unwrap_or_default(),
        script_id: r.get(5)?,
        events: serde_json::from_str(&events).unwrap_or_default(),
        kind: r.get(7)?,
        url: r.get(8)?,
        created_at: r.get(9)?,
    })
}

impl Store {
    pub fn create_subscription(
        &self,
        user_id: i64,
        script_id: &str,
        events: &[String],
        kind: &str,
        url: &str,
    ) -> Result<i64> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO subscriptions (user_id, script_id, events, kind, url, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                user_id,
                script_id,
                serde_json::to_string(events).unwrap_or_else(|_| "[]".into()),
                kind,
                url,
                cue_core::now_ms()
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn subscriptions_for_user(&self, user_id: i64) -> Result<Vec<SubscriptionRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} FROM subscriptions s JOIN users u ON u.id = s.user_id WHERE s.user_id = ?1 ORDER BY s.id"
        ))?;
        stmt.query_map([user_id], row)?.collect()
    }

    pub fn subscriptions_for_script(&self, script_id: &str) -> Result<Vec<SubscriptionRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} FROM subscriptions s JOIN users u ON u.id = s.user_id WHERE s.script_id = ?1 ORDER BY s.id"
        ))?;
        stmt.query_map([script_id], row)?.collect()
    }

    /// Delete one of `user_id`'s subscriptions.
    pub fn delete_subscription(&self, id: i64, user_id: i64) -> Result<bool> {
        let n = self.conn().execute(
            "DELETE FROM subscriptions WHERE id = ?1 AND user_id = ?2",
            params![id, user_id],
        )?;
        Ok(n > 0)
    }
}

#[cfg(test)]
impl Store {
    pub fn delete_user_for_test(&self, id: i64) {
        self.conn()
            .execute("DELETE FROM users WHERE id = ?1", [id])
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use crate::store::{Store, UserKind};

    #[test]
    fn subscriptions_crud() {
        let s = Store::open_memory().unwrap();
        let a = s.create_user("alice", UserKind::Local, None, None).unwrap();
        let b = s.create_user("bob", UserKind::Local, None, None).unwrap();
        let id = s
            .create_subscription(a, "deploy", &["failed".into()], "ntfy", "https://ntfy.sh/a")
            .unwrap();
        s.create_subscription(b, "other", &["succeeded".into()], "webhook", "https://x/b")
            .unwrap();
        let mine = s.subscriptions_for_user(a).unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].user, "alice");
        assert_eq!(mine[0].events, vec!["failed"]);
        assert_eq!(s.subscriptions_for_script("deploy").unwrap().len(), 1);
        assert!(!s.delete_subscription(id, b).unwrap(), "only the owner");
        assert!(s.delete_subscription(id, a).unwrap());
        assert!(s.subscriptions_for_user(a).unwrap().is_empty());
        // Deleting the user removes their subscriptions.
        s.delete_user_for_test(b);
        assert!(s.subscriptions_for_script("other").unwrap().is_empty());
    }
}
