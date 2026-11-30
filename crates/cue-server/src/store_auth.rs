//! Users, sessions, API tokens and the audit log (DESIGN §9, §10, §11.3).
//! Secrets are never stored: sessions and tokens are keyed by a hash.

use cue_core::access::Scope;
use rusqlite::{OptionalExtension, Row, params};
use serde::Serialize;

use super::{Page, Result, Store};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UserKind {
    Local,
    Proxy,
    Oidc,
}

impl UserKind {
    fn as_str(self) -> &'static str {
        match self {
            UserKind::Local => "local",
            UserKind::Proxy => "proxy",
            UserKind::Oidc => "oidc",
        }
    }
    fn parse(s: &str) -> Self {
        match s {
            "proxy" => UserKind::Proxy,
            "oidc" => UserKind::Oidc,
            _ => UserKind::Local,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UserRow {
    pub id: i64,
    pub username: String,
    pub kind: UserKind,
    pub display_name: Option<String>,
    #[serde(skip)]
    pub password_hash: Option<String>,
    pub disabled: bool,
    /// External groups snapshotted at the last interactive login.
    pub groups: Vec<String>,
    pub created_at: i64,
    pub last_login_at: Option<i64>,
}

const USER_COLS: &str =
    "id, username, kind, display_name, password_hash, disabled, groups, created_at, last_login_at";

fn user_row(r: &Row) -> Result<UserRow> {
    let groups: String = r.get(6)?;
    Ok(UserRow {
        id: r.get(0)?,
        username: r.get(1)?,
        kind: UserKind::parse(&r.get::<_, String>(2)?),
        display_name: r.get(3)?,
        password_hash: r.get(4)?,
        disabled: r.get::<_, i64>(5)? != 0,
        groups: serde_json::from_str(&groups).unwrap_or_default(),
        created_at: r.get(7)?,
        last_login_at: r.get(8)?,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionRow {
    #[serde(skip)]
    pub id_hash: String,
    /// Short, non-secret id for listing and revoking.
    #[serde(rename = "id")]
    pub public_id: String,
    #[serde(skip)]
    pub user_id: i64,
    #[serde(skip)]
    pub csrf: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub expires_at: i64,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    /// OIDC only: the ID token, sent as `id_token_hint` on logout.
    #[serde(skip)]
    pub id_token: Option<String>,
}

const SESSION_COLS: &str = "id_hash, public_id, user_id, csrf, created_at, last_seen_at, expires_at, ip, user_agent, id_token";

fn session_row(r: &Row) -> Result<SessionRow> {
    Ok(SessionRow {
        id_hash: r.get(0)?,
        public_id: r.get(1)?,
        user_id: r.get(2)?,
        csrf: r.get(3)?,
        created_at: r.get(4)?,
        last_seen_at: r.get(5)?,
        expires_at: r.get(6)?,
        ip: r.get(7)?,
        user_agent: r.get(8)?,
        id_token: r.get(9)?,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenKind {
    Personal,
    Service,
}

#[derive(Debug, Clone, Serialize)]
pub struct TokenRow {
    /// The public prefix (`cue_<id>_...`).
    pub id: String,
    pub kind: TokenKind,
    #[serde(skip)]
    pub owner_id: Option<i64>,
    /// Owner's username (filled on read).
    pub owner: Option<String>,
    pub name: String,
    #[serde(skip)]
    pub hash: String,
    pub scope: Option<Scope>,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub last_used_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

const TOKEN_COLS: &str = "t.id, t.kind, t.owner_id, u.username, t.name, t.hash, t.scope, t.created_at, \
     t.expires_at, t.last_used_at, t.revoked_at";

fn token_row(r: &Row) -> Result<TokenRow> {
    let scope: Option<String> = r.get(6)?;
    Ok(TokenRow {
        id: r.get(0)?,
        kind: if r.get::<_, String>(1)? == "service" {
            TokenKind::Service
        } else {
            TokenKind::Personal
        },
        owner_id: r.get(2)?,
        owner: r.get(3)?,
        name: r.get(4)?,
        hash: r.get(5)?,
        scope: scope.and_then(|s| serde_json::from_str(&s).ok()),
        created_at: r.get(7)?,
        expires_at: r.get(8)?,
        last_used_at: r.get(9)?,
        revoked_at: r.get(10)?,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditRow {
    pub id: i64,
    pub at: i64,
    pub actor: String,
    pub action: String,
    pub target: Option<String>,
    pub detail: serde_json::Value,
}

impl Store {
    // -- users ---------------------------------------------------------------

    pub fn create_user(
        &self,
        username: &str,
        kind: UserKind,
        display_name: Option<&str>,
        password_hash: Option<&str>,
    ) -> Result<i64> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO users (username, kind, display_name, password_hash, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![username, kind.as_str(), display_name, password_hash, cue_core::now_ms()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn user(&self, id: i64) -> Result<Option<UserRow>> {
        self.conn()
            .query_row(
                &format!("SELECT {USER_COLS} FROM users WHERE id = ?1"),
                [id],
                user_row,
            )
            .optional()
    }

    pub fn user_by_name(&self, username: &str) -> Result<Option<UserRow>> {
        self.conn()
            .query_row(
                &format!("SELECT {USER_COLS} FROM users WHERE username = ?1"),
                [username],
                user_row,
            )
            .optional()
    }

    pub fn list_users(&self) -> Result<Vec<UserRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!("SELECT {USER_COLS} FROM users ORDER BY username"))?;
        stmt.query_map([], user_row)?.collect()
    }

    pub fn set_password(&self, username: &str, hash: &str) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE users SET password_hash = ?2 WHERE username = ?1",
            params![username, hash],
        )?;
        Ok(n > 0)
    }

    pub fn set_display_name(&self, id: i64, name: Option<&str>) -> Result<()> {
        self.conn().execute(
            "UPDATE users SET display_name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(())
    }

    pub fn set_disabled(&self, username: &str, disabled: bool) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE users SET disabled = ?2 WHERE username = ?1",
            params![username, disabled as i64],
        )?;
        Ok(n > 0)
    }

    /// An interactive login: refresh the group snapshot used by personal tokens.
    pub fn record_login(&self, id: i64, groups: &[String], now: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE users SET last_login_at = ?2, groups = ?3 WHERE id = ?1",
            params![
                id,
                now,
                serde_json::to_string(groups).unwrap_or_else(|_| "[]".into())
            ],
        )?;
        Ok(())
    }

    /// Create or refresh a user whose identity comes from a proxy or IdP.
    pub fn upsert_external_user(
        &self,
        username: &str,
        kind: UserKind,
        groups: &[String],
        now: i64,
    ) -> Result<UserRow> {
        if self.user_by_name(username)?.is_none() {
            // A concurrent insert may win; the UNIQUE constraint makes that safe.
            let _ = self.create_user(username, kind, None, None);
        }
        let user = self
            .user_by_name(username)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        self.record_login(user.id, groups, now)?;
        self.user(user.id)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)
    }

    // -- sessions ------------------------------------------------------------

    pub fn create_session(&self, s: &SessionRow) -> Result<()> {
        self.conn().execute(
            &format!(
                "INSERT INTO sessions ({SESSION_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)"
            ),
            params![
                s.id_hash,
                s.public_id,
                s.user_id,
                s.csrf,
                s.created_at,
                s.last_seen_at,
                s.expires_at,
                s.ip,
                s.user_agent,
                s.id_token
            ],
        )?;
        Ok(())
    }

    pub fn session(&self, id_hash: &str) -> Result<Option<SessionRow>> {
        self.conn()
            .query_row(
                &format!("SELECT {SESSION_COLS} FROM sessions WHERE id_hash = ?1"),
                [id_hash],
                session_row,
            )
            .optional()
    }

    pub fn touch_session(&self, id_hash: &str, now: i64, expires_at: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE sessions SET last_seen_at = ?2, expires_at = ?3 WHERE id_hash = ?1",
            params![id_hash, now, expires_at],
        )?;
        Ok(())
    }

    pub fn sessions_for(&self, user_id: i64) -> Result<Vec<SessionRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {SESSION_COLS} FROM sessions WHERE user_id = ?1 ORDER BY created_at DESC"
        ))?;
        stmt.query_map([user_id], session_row)?.collect()
    }

    pub fn delete_session(&self, id_hash: &str) -> Result<()> {
        self.conn()
            .execute("DELETE FROM sessions WHERE id_hash = ?1", [id_hash])?;
        Ok(())
    }

    pub fn delete_session_public(&self, user_id: i64, public_id: &str) -> Result<bool> {
        let n = self.conn().execute(
            "DELETE FROM sessions WHERE user_id = ?1 AND public_id = ?2",
            params![user_id, public_id],
        )?;
        Ok(n > 0)
    }

    pub fn delete_sessions_for(&self, user_id: i64) -> Result<()> {
        self.conn()
            .execute("DELETE FROM sessions WHERE user_id = ?1", [user_id])?;
        Ok(())
    }

    pub fn delete_expired_sessions(&self, now: i64) -> Result<usize> {
        self.conn()
            .execute("DELETE FROM sessions WHERE expires_at < ?1", [now])
    }

    // -- tokens --------------------------------------------------------------

    pub fn create_token(&self, t: &TokenRow) -> Result<()> {
        self.conn().execute(
            "INSERT INTO api_tokens (id, kind, owner_id, name, hash, scope, created_at, expires_at, last_used_at, revoked_at) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                t.id,
                match t.kind {
                    TokenKind::Personal => "personal",
                    TokenKind::Service => "service",
                },
                t.owner_id,
                t.name,
                t.hash,
                t.scope.as_ref().and_then(|s| serde_json::to_string(s).ok()),
                t.created_at,
                t.expires_at,
                t.last_used_at,
                t.revoked_at
            ],
        )?;
        Ok(())
    }

    pub fn token_by_hash(&self, hash: &str) -> Result<Option<TokenRow>> {
        self.conn()
            .query_row(
                &format!(
                    "SELECT {TOKEN_COLS} FROM api_tokens t LEFT JOIN users u ON u.id = t.owner_id WHERE t.hash = ?1"
                ),
                [hash],
                token_row,
            )
            .optional()
    }

    /// Tokens owned by `owner`, or every token when `None`.
    pub fn tokens(&self, owner: Option<i64>) -> Result<Vec<TokenRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {TOKEN_COLS} FROM api_tokens t LEFT JOIN users u ON u.id = t.owner_id \
             WHERE ?1 IS NULL OR t.owner_id = ?1 ORDER BY t.created_at DESC, t.id"
        ))?;
        stmt.query_map([owner], token_row)?.collect()
    }

    pub fn touch_token(&self, id: &str, now: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE api_tokens SET last_used_at = ?2 WHERE id = ?1",
            params![id, now],
        )?;
        Ok(())
    }

    /// Revoke a token; `owner` restricts to that user's tokens (`None` = admin).
    pub fn revoke_token(&self, id: &str, owner: Option<i64>, now: i64) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE api_tokens SET revoked_at = ?3 \
             WHERE id = ?1 AND revoked_at IS NULL AND (?2 IS NULL OR owner_id = ?2)",
            params![id, owner, now],
        )?;
        Ok(n > 0)
    }

    // -- audit ---------------------------------------------------------------

    pub fn audit(
        &self,
        at: i64,
        actor: &str,
        action: &str,
        target: Option<&str>,
        detail: serde_json::Value,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT INTO audit_events (at, actor, action, target, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![at, actor, action, target, detail.to_string()],
        )?;
        Ok(())
    }

    /// Newest first; the cursor is the last id of the previous page.
    pub fn list_audit(&self, limit: usize, cursor: Option<&str>) -> Result<Page<AuditRow>> {
        let limit = limit.clamp(1, 500);
        let before: i64 = cursor.and_then(|c| c.parse().ok()).unwrap_or(i64::MAX);
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, at, actor, action, target, detail FROM audit_events WHERE id < ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let mut items: Vec<AuditRow> = stmt
            .query_map(params![before, (limit + 1) as i64], |r| {
                let detail: String = r.get(5)?;
                Ok(AuditRow {
                    id: r.get(0)?,
                    at: r.get(1)?,
                    actor: r.get(2)?,
                    action: r.get(3)?,
                    target: r.get(4)?,
                    detail: serde_json::from_str(&detail).unwrap_or_default(),
                })
            })?
            .collect::<Result<_>>()?;
        let next_cursor = if items.len() > limit {
            items.truncate(limit);
            items.last().map(|a| a.id.to_string())
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }
}

#[cfg(test)]
#[path = "store_auth_tests.rs"]
mod tests;
