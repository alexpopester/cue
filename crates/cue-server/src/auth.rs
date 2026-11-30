//! Authentication (DESIGN §10.1–10.3): who is calling. Authorization data
//! (grants) comes from `access.toml` via [`cue_core::access`].
//!
//! Identity sources, in order: `none` mode (anonymous admin), bearer API
//! token, session cookie (`local`), trusted proxy headers (`proxy`).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, RwLock};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use cue_core::access::{AccessConfig, PermSet, Principal, Scope};
use cue_core::config::{AuthConfig, AuthMode, Script};

use crate::AppState;
use crate::secret::{self, ct_eq};
use crate::store::{RunRow, SessionRow, TokenKind, UserKind};

pub const COOKIE: &str = "cue_session";
pub const CSRF_HEADER: &str = "x-csrf-token";

/// Failed logins per username before further attempts are refused.
const MAX_FAILURES: u32 = 5;
const FAILURE_WINDOW_MS: i64 = 15 * 60 * 1000;
/// Write `last_seen_at` / `last_login_at` at most this often.
const TOUCH_EVERY_MS: i64 = 60 * 1000;

pub struct Auth {
    pub cfg: AuthConfig,
    pub secure_cookies: bool,
    access: RwLock<Arc<AccessConfig>>,
    failures: Mutex<HashMap<String, (u32, i64)>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Via {
    /// `auth.mode = "none"`.
    Anonymous,
    Session {
        id_hash: String,
        csrf: String,
    },
    Token {
        id: String,
        scope: Option<Scope>,
    },
    Proxy,
}

/// The authenticated caller, attached to every API request.
#[derive(Debug, Clone)]
pub struct Identity {
    /// Username, `service:<name>` or `anonymous`. Recorded on runs.
    pub user: String,
    pub user_id: Option<i64>,
    pub display_name: Option<String>,
    pub principal: Principal,
    pub via: Via,
}

impl Identity {
    pub fn admin(&self) -> bool {
        self.principal.admin
    }

    pub fn is_token(&self) -> bool {
        matches!(self.via, Via::Token { .. })
    }

    pub fn kind(&self) -> &'static str {
        match self.via {
            Via::Anonymous => "anonymous",
            Via::Session { .. } => "session",
            Via::Token { .. } => "token",
            Via::Proxy => "proxy",
        }
    }

    /// Value the client sends back in `X-CSRF-Token`.
    pub fn csrf(&self) -> &str {
        match &self.via {
            Via::Session { csrf, .. } => csrf,
            _ => "-",
        }
    }
}

impl Auth {
    pub fn new(cfg: AuthConfig, public_url: Option<&str>, access: AccessConfig) -> Self {
        Self {
            secure_cookies: public_url.is_some_and(|u| u.starts_with("https://")),
            cfg,
            access: RwLock::new(Arc::new(access)),
            failures: Mutex::new(HashMap::new()),
        }
    }

    pub fn mode(&self) -> AuthMode {
        self.cfg.mode
    }

    pub fn access(&self) -> Arc<AccessConfig> {
        self.access
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn set_access(&self, a: AccessConfig) {
        *self.access.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(a);
    }

    /// Effective permissions of `id` on `script`. Service tokens get exactly
    /// their scope; everyone else gets their grants.
    pub fn perms(&self, id: &Identity, script: &Script) -> PermSet {
        match &id.via {
            Via::Token {
                scope: Some(scope), ..
            } => scope.perms_for(script.id.as_str(), &script.tags),
            _ => self
                .access()
                .script_perms(&id.principal, script.id.as_str(), &script.tags),
        }
    }

    // -- login rate limiting -------------------------------------------------

    pub fn locked_out(&self, username: &str, now: i64) -> bool {
        let f = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        f.get(&username.to_lowercase())
            .is_some_and(|(n, since)| *n >= MAX_FAILURES && now - since < FAILURE_WINDOW_MS)
    }

    pub fn record_failure(&self, username: &str, now: i64) {
        let mut f = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        if f.len() > 10_000 {
            f.retain(|_, (_, since)| now - *since < FAILURE_WINDOW_MS);
        }
        let e = f.entry(username.to_lowercase()).or_insert((0, now));
        if now - e.1 >= FAILURE_WINDOW_MS {
            *e = (0, now);
        }
        e.0 += 1;
    }

    pub fn clear_failures(&self, username: &str) {
        self.failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&username.to_lowercase());
    }

    // -- cookies -------------------------------------------------------------

    pub fn session_cookie(&self, secret: &str) -> String {
        format!(
            "{COOKIE}={secret}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
            self.cfg.session_max.as_secs(),
            if self.secure_cookies { "; Secure" } else { "" }
        )
    }

    pub fn clear_cookie(&self) -> String {
        format!(
            "{COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{}",
            if self.secure_cookies { "; Secure" } else { "" }
        )
    }
}

/// Create a session row for `user_id`; returns (cookie secret, row).
pub fn new_session(
    st: &AppState,
    user_id: i64,
    ip: Option<String>,
    user_agent: Option<String>,
    id_token: Option<String>,
) -> Result<(String, SessionRow), rusqlite::Error> {
    let now = cue_core::now_ms();
    let secret = secret::random_hex(32);
    let id_hash = secret::digest(&secret);
    let row = SessionRow {
        public_id: id_hash[..12].to_string(),
        id_hash,
        user_id,
        csrf: secret::random_hex(16),
        created_at: now,
        last_seen_at: now,
        expires_at: now + st.auth.cfg.session_idle.as_millis() as i64,
        ip,
        user_agent: user_agent.map(|u| u.chars().take(200).collect()),
        id_token,
    };
    st.store.create_session(&row)?;
    Ok((secret, row))
}

pub fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

pub fn peer_ip(req: &Request) -> Option<IpAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
}

/// Why authentication failed: a 401 with this detail.
struct Unauthorized(&'static str);

fn anonymous() -> Identity {
    Identity {
        user: "anonymous".into(),
        user_id: None,
        display_name: None,
        principal: Principal {
            user: "anonymous".into(),
            groups: Default::default(),
            admin: true,
        },
        via: Via::Anonymous,
    }
}

/// Work out who is calling. `Ok(None)` means "not logged in".
fn identify(st: &AppState, req: &Request) -> Result<Option<Identity>, Unauthorized> {
    let auth = &st.auth;
    if auth.mode() == AuthMode::None {
        return Ok(Some(anonymous()));
    }
    let headers = req.headers();
    let now = cue_core::now_ms();
    let db = |e: rusqlite::Error| {
        crate::warn!("auth lookup failed: {e}");
        Unauthorized("authentication unavailable")
    };

    // 1. Bearer token.
    if let Some(value) = headers.get(header::AUTHORIZATION) {
        let token = value
            .to_str()
            .ok()
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|t| secret::is_api_token(t))
            .ok_or(Unauthorized("malformed Authorization header"))?;
        let row = st
            .store
            .token_by_hash(&secret::digest(token))
            .map_err(db)?
            .ok_or(Unauthorized("invalid token"))?;
        if row.revoked_at.is_some() || row.expires_at.is_some_and(|e| e <= now) {
            return Err(Unauthorized("token revoked or expired"));
        }
        if row.last_used_at.is_none_or(|t| now - t > TOUCH_EVERY_MS) {
            let _ = st.store.touch_token(&row.id, now);
        }
        let access = auth.access();
        return match row.kind {
            TokenKind::Service => {
                let user = format!("service:{}", row.name);
                Ok(Some(Identity {
                    principal: Principal {
                        user: user.clone(),
                        groups: Default::default(),
                        admin: false,
                    },
                    user,
                    user_id: None,
                    display_name: Some(row.name.clone()),
                    via: Via::Token {
                        id: row.id,
                        scope: Some(row.scope.unwrap_or_default()),
                    },
                }))
            }
            TokenKind::Personal => {
                let owner = row
                    .owner_id
                    .and_then(|id| st.store.user(id).ok().flatten())
                    .filter(|u| !u.disabled)
                    .ok_or(Unauthorized("token owner is disabled or gone"))?;
                // Bound the offboarding gap for externally managed users.
                if owner.kind != UserKind::Local {
                    let cutoff = i64::from(auth.cfg.token_inactivity_days) * 86_400_000;
                    if owner.last_login_at.is_none_or(|t| now - t > cutoff) {
                        return Err(Unauthorized(
                            "token owner has not logged in recently; log in to reactivate tokens",
                        ));
                    }
                }
                Ok(Some(Identity {
                    principal: access.principal(&owner.username, &owner.groups),
                    user: owner.username,
                    user_id: Some(owner.id),
                    display_name: owner.display_name,
                    via: Via::Token {
                        id: row.id,
                        scope: None,
                    },
                }))
            }
        };
    }

    match auth.mode() {
        AuthMode::None => unreachable!(),
        // 2. Session cookie.
        AuthMode::Local | AuthMode::Oidc => {
            let Some(secret) = cookie_value(headers, COOKIE).filter(|s| !s.is_empty()) else {
                return Ok(None);
            };
            let id_hash = secret::digest(secret);
            let Some(s) = st.store.session(&id_hash).map_err(db)? else {
                return Ok(None);
            };
            let max = auth.cfg.session_max.as_millis() as i64;
            if s.expires_at <= now || now - s.created_at >= max {
                let _ = st.store.delete_session(&id_hash);
                return Ok(None);
            }
            let Some(user) = st
                .store
                .user(s.user_id)
                .map_err(db)?
                .filter(|u| !u.disabled)
            else {
                let _ = st.store.delete_session(&id_hash);
                return Ok(None);
            };
            if now - s.last_seen_at > TOUCH_EVERY_MS {
                let idle = auth.cfg.session_idle.as_millis() as i64;
                let _ = st
                    .store
                    .touch_session(&id_hash, now, (now + idle).min(s.created_at + max));
            }
            Ok(Some(Identity {
                principal: auth.access().principal(&user.username, &user.groups),
                user: user.username,
                user_id: Some(user.id),
                display_name: user.display_name,
                via: Via::Session {
                    id_hash,
                    csrf: s.csrf,
                },
            }))
        }
        // 3. Trusted reverse proxy headers.
        AuthMode::Proxy => {
            let pc = &auth.cfg.proxy;
            let trusted =
                peer_ip(req).is_some_and(|ip| pc.trusted_proxies.iter().any(|c| c.contains(ip)));
            if !trusted {
                return Ok(None);
            }
            let Some(username) = headers
                .get(pc.user_header.as_str())
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|u| !u.is_empty())
            else {
                return Ok(None);
            };
            let mut groups: Vec<String> = headers
                .get(pc.groups_header.as_str())
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .split(',')
                .map(|g| g.trim().to_string())
                .filter(|g| !g.is_empty())
                .collect();
            groups.sort();
            groups.dedup();
            let user = match st.store.user_by_name(username).map_err(db)? {
                Some(u)
                    if u.groups == groups
                        && u.last_login_at.is_some_and(|t| now - t < TOUCH_EVERY_MS) =>
                {
                    u
                }
                _ => st
                    .store
                    .upsert_external_user(username, UserKind::Proxy, &groups, now)
                    .map_err(db)?,
            };
            if user.disabled {
                return Err(Unauthorized("user is disabled"));
            }
            Ok(Some(Identity {
                principal: auth.access().principal(&user.username, &groups),
                user: user.username,
                user_id: Some(user.id),
                display_name: user.display_name,
                via: Via::Proxy,
            }))
        }
    }
}

/// Endpoints reachable without logging in (paths relative to `/api/v1`).
fn is_public(path: &str) -> bool {
    matches!(
        path,
        "" | "/"
            | "/openapi.json"
            | "/auth/info"
            | "/auth/login"
            | "/auth/logout"
            | "/auth/oidc/login"
            | "/auth/oidc/callback"
    )
}

pub(crate) fn host_of(origin: &str) -> &str {
    let rest = origin.split_once("://").map(|(_, r)| r).unwrap_or(origin);
    rest.split('/').next().unwrap_or(rest)
}

/// Reject cross-site state-changing requests for ambient credentials
/// (cookies, proxy auth, `none` mode). Tokens aren't ambient, so are exempt.
fn csrf_ok(id: &Identity, headers: &HeaderMap) -> bool {
    if id.is_token() {
        return true;
    }
    let h = |n: &str| headers.get(n).and_then(|v| v.to_str().ok());
    if h("sec-fetch-site") == Some("cross-site") {
        return false;
    }
    if let (Some(origin), Some(host)) = (h("origin"), h("host"))
        && host_of(origin) != host
    {
        return false;
    }
    match &id.via {
        Via::Session { csrf, .. } => h(CSRF_HEADER).is_some_and(|v| ct_eq(v, csrf)),
        _ => true,
    }
}

/// Middleware for `/api/v1`: attaches [`Identity`], enforces login and CSRF.
pub async fn middleware(State(st): State<Arc<AppState>>, mut req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let path = path.strip_prefix("/api/v1").unwrap_or(path).to_string();
    let id = match identify(&st, &req) {
        Ok(id) => id,
        Err(Unauthorized(why)) => return crate::api::unauthorized(why),
    };
    match id {
        Some(id) => {
            let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
            if !safe && !csrf_ok(&id, req.headers()) {
                return crate::api::problem(
                    StatusCode::FORBIDDEN,
                    "CSRF check failed",
                    "send the X-CSRF-Token header from /api/v1/me with state-changing requests",
                );
            }
            req.extensions_mut().insert(id);
        }
        None if is_public(&path) => {}
        None => return crate::api::unauthorized("log in first"),
    }
    next.run(req).await
}

/// May `id` see this run? (`view_runs:all`, or `:own` and it's theirs.)
pub fn can_view_run(st: &AppState, id: &Identity, row: &RunRow) -> bool {
    if id.admin() {
        return true;
    }
    let loaded = st.loaded();
    let Some(script) = loaded.scripts.get(&row.script_id) else {
        return false;
    };
    let p = st.auth.perms(id, script);
    p.has(cue_core::access::Perm::ViewRunsAll)
        || (p.has(cue_core::access::Perm::ViewRunsOwn) && row.user == id.user)
}

pub fn can_stop_run(st: &AppState, id: &Identity, row: &RunRow) -> bool {
    if id.admin() {
        return true;
    }
    let loaded = st.loaded();
    let Some(script) = loaded.scripts.get(&row.script_id) else {
        return false;
    };
    let p = st.auth.perms(id, script);
    p.has(cue_core::access::Perm::StopRunsAll)
        || (p.has(cue_core::access::Perm::StopRunsOwn) && row.user == id.user)
}

impl IntoResponse for Unauthorized {
    fn into_response(self) -> Response {
        crate::api::unauthorized(self.0)
    }
}
