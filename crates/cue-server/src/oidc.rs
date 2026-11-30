//! OpenID Connect login (DESIGN §10.1), behind the `oidc` cargo feature.
//!
//! Authorization code flow with PKCE (S256), `state` bound to the browser by
//! a short-lived cookie, and `nonce` checked in the ID token. The ID token
//! comes straight from the token endpoint over TLS, so per OIDC Core
//! §3.1.3.7 the TLS server check stands in for a signature check: no JWKS or
//! JWT crypto is needed. Claims (iss, aud/azp, exp, nonce) are still checked.

use std::collections::HashMap;
use std::sync::Mutex;

use cue_core::config::{OidcConfig, TokenAuth};
use serde_json::{Map, Value as J};

use crate::httpc::HttpClient;
use crate::secret;

pub const STATE_COOKIE: &str = "cue_oidc";
pub const PENDING_TTL_MS: i64 = 10 * 60 * 1000;
const MAX_PENDING: usize = 10_000;
const DISCOVERY_TTL_MS: i64 = 60 * 60 * 1000;
const CLOCK_SKEW_S: i64 = 60;

// ---------------------------------------------------------------------------
// Encoding helpers (in-tree to avoid base64/url crates)
// ---------------------------------------------------------------------------

const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const B64STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_with(data: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        let chars = chunk.len() + 1;
        for i in 0..4 {
            if i < chars {
                out.push(alphabet[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

pub fn b64url_encode(data: &[u8]) -> String {
    b64_with(data, B64URL, false)
}

pub fn b64_std(data: &[u8]) -> String {
    b64_with(data, B64STD, true)
}

/// Unpadded base64url (padding tolerated).
pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    if s.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0;
    for c in s.bytes() {
        let v = B64URL.iter().position(|&a| a == c)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// RFC 3986 percent-encoding of everything but unreserved characters.
pub fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// First value of `name` in a query string or form body.
pub fn query_param(query: &str, name: &str) -> Option<String> {
    query
        .split('&')
        .map(|kv| kv.split_once('=').unwrap_or((kv, "")))
        .find(|(k, _)| percent_decode(k) == name)
        .map(|(_, v)| percent_decode(v))
}

pub fn pkce_challenge(verifier: &str) -> String {
    b64url_encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref())
}

/// Server-side twin of the UI's `safeNext`: same-origin paths only.
pub fn safe_next(next: Option<&str>) -> String {
    match next {
        Some(n)
            if n.starts_with('/')
                && !n.starts_with("//")
                && !n.starts_with("/\\")
                && !n.starts_with("/login") =>
        {
            n.to_string()
        }
        _ => "/".into(),
    }
}

// ---------------------------------------------------------------------------
// Protocol pieces
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Discovery {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: Option<String>,
    pub end_session_endpoint: Option<String>,
}

impl Discovery {
    pub fn parse(body: &str, expected_issuer: &str) -> Result<Self, String> {
        let v: J = serde_json::from_str(body).map_err(|e| format!("discovery document: {e}"))?;
        let s = |k: &str| v.get(k).and_then(J::as_str).map(String::from);
        let issuer = s("issuer").ok_or("discovery document has no issuer")?;
        if issuer.trim_end_matches('/') != expected_issuer.trim_end_matches('/') {
            return Err(format!(
                "discovery issuer {issuer:?} does not match configured issuer {expected_issuer:?}"
            ));
        }
        Ok(Self {
            authorization_endpoint: s("authorization_endpoint")
                .ok_or("discovery has no authorization_endpoint")?,
            token_endpoint: s("token_endpoint").ok_or("discovery has no token_endpoint")?,
            userinfo_endpoint: s("userinfo_endpoint"),
            end_session_endpoint: s("end_session_endpoint"),
        })
    }
}

pub fn authorize_url(
    d: &Discovery,
    cfg: &OidcConfig,
    redirect_uri: &str,
    state: &str,
    nonce: &str,
    challenge: &str,
) -> String {
    let scope = cfg.scopes.join(" ");
    let params = [
        ("response_type", "code"),
        ("client_id", cfg.client_id.as_str()),
        ("redirect_uri", redirect_uri),
        ("scope", scope.as_str()),
        ("state", state),
        ("nonce", nonce),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
    ];
    let q: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{k}={}", form_encode(v)))
        .collect();
    let sep = if d.authorization_endpoint.contains('?') {
        '&'
    } else {
        '?'
    };
    format!("{}{sep}{}", d.authorization_endpoint, q.join("&"))
}

/// (Authorization header, form body) for the token request.
pub fn token_request(
    cfg: &OidcConfig,
    redirect_uri: &str,
    code: &str,
    verifier: &str,
) -> (Option<String>, String) {
    let secret = cfg.client_secret.as_deref().unwrap_or("");
    let mut fields = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("code_verifier", verifier),
    ];
    let auth = match cfg.token_auth {
        // RFC 6749 §2.3.1: form-encode id and secret before Basic.
        TokenAuth::Basic => Some(format!(
            "Basic {}",
            b64_std(format!("{}:{}", form_encode(&cfg.client_id), form_encode(secret)).as_bytes())
        )),
        TokenAuth::Post => {
            fields.push(("client_id", &cfg.client_id));
            fields.push(("client_secret", secret));
            None
        }
    };
    let body: Vec<String> = fields
        .iter()
        .map(|(k, v)| format!("{k}={}", form_encode(v)))
        .collect();
    (auth, body.join("&"))
}

pub fn decode_id_token(jwt: &str) -> Result<Map<String, J>, String> {
    let mut parts = jwt.split('.');
    let (Some(_header), Some(payload), Some(_sig), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("ID token is not a JWT".into());
    };
    let bytes = b64url_decode(payload).ok_or("ID token payload is not base64url")?;
    match serde_json::from_slice(&bytes) {
        Ok(J::Object(m)) => Ok(m),
        _ => Err("ID token payload is not a JSON object".into()),
    }
}

pub fn validate_claims(
    c: &Map<String, J>,
    cfg: &OidcConfig,
    nonce: &str,
    now_s: i64,
) -> Result<(), String> {
    let s = |k: &str| c.get(k).and_then(J::as_str);
    if s("iss").map(|i| i.trim_end_matches('/')) != Some(cfg.issuer.trim_end_matches('/')) {
        return Err("ID token issuer does not match".into());
    }
    let auds: Vec<&str> = match c.get("aud") {
        Some(J::String(a)) => vec![a.as_str()],
        Some(J::Array(a)) => a.iter().filter_map(J::as_str).collect(),
        _ => vec![],
    };
    if !auds.contains(&cfg.client_id.as_str()) {
        return Err("ID token audience does not include this client".into());
    }
    if auds.len() > 1 && s("azp") != Some(cfg.client_id.as_str()) {
        return Err("ID token has several audiences but azp is not this client".into());
    }
    match c.get("exp").and_then(J::as_i64) {
        Some(exp) if exp + CLOCK_SKEW_S > now_s => {}
        _ => return Err("ID token expired".into()),
    }
    match s("nonce") {
        Some(n) if secret::ct_eq(n, nonce) => {}
        _ => return Err("ID token nonce does not match this login".into()),
    }
    if s("sub").is_none_or(str::is_empty) {
        return Err("ID token has no sub".into());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcIdentity {
    pub username: String,
    pub display_name: Option<String>,
    pub groups: Vec<String>,
}

fn groups_from(v: &J) -> Option<Vec<String>> {
    let raw: Vec<String> = match v {
        J::Array(a) => a.iter().filter_map(J::as_str).map(String::from).collect(),
        J::String(s) => s.split(',').map(String::from).collect(),
        _ => return None,
    };
    // Keycloak's full-path group names look like "/ops".
    let mut g: Vec<String> = raw
        .iter()
        .map(|g| g.trim().trim_start_matches('/').to_string())
        .filter(|g| !g.is_empty())
        .collect();
    g.sort();
    g.dedup();
    Some(g)
}

pub fn extract_identity(
    claims: &Map<String, J>,
    userinfo: Option<&Map<String, J>>,
    cfg: &OidcConfig,
) -> Result<OidcIdentity, String> {
    let sub = claims.get("sub").and_then(J::as_str).unwrap_or("");
    if let Some(ui) = userinfo
        && ui.get("sub").and_then(J::as_str) != Some(sub)
    {
        return Err("userinfo sub does not match the ID token".into());
    }
    let pick = |k: &str| {
        claims
            .get(k)
            .or_else(|| userinfo.and_then(|u| u.get(k)))
            .filter(|v| !v.is_null())
    };
    let username = pick(&cfg.username_claim)
        .and_then(J::as_str)
        .filter(|u| !u.trim().is_empty())
        .unwrap_or(sub)
        .trim()
        .to_string();
    if username.is_empty() || username.starts_with("service:") || username.len() > 128 {
        return Err(format!(
            "unusable username {username:?} from the identity provider"
        ));
    }
    let groups = pick(&cfg.groups_claim)
        .and_then(groups_from)
        .unwrap_or_default();
    let display_name = pick("name").and_then(J::as_str).map(String::from);
    Ok(OidcIdentity {
        username,
        display_name,
        groups,
    })
}

// ---------------------------------------------------------------------------
// Pending logins (state -> nonce, PKCE verifier, return path)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PendingLogin {
    pub nonce: String,
    pub verifier: String,
    pub next: String,
    pub created_ms: i64,
}

#[derive(Default)]
pub struct Pending(Mutex<HashMap<String, PendingLogin>>);

impl Pending {
    pub fn insert(&self, state: String, p: PendingLogin) {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if m.len() >= MAX_PENDING {
            let now = p.created_ms;
            m.retain(|_, v| now - v.created_ms < PENDING_TTL_MS);
            if m.len() >= MAX_PENDING {
                m.clear();
            }
        }
        m.insert(state, p);
    }

    /// Remove and return a pending login if it exists and hasn't expired.
    pub fn take(&self, state: &str, now_ms: i64) -> Option<PendingLogin> {
        let p = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(state)?;
        (now_ms - p.created_ms <= PENDING_TTL_MS).then_some(p)
    }
}

// ---------------------------------------------------------------------------
// The flow
// ---------------------------------------------------------------------------

pub struct Oidc {
    pub cfg: OidcConfig,
    pub redirect_uri: String,
    http: HttpClient,
    discovery: tokio::sync::Mutex<Option<(Discovery, i64)>>,
    pending: Pending,
}

impl Oidc {
    pub fn new(cfg: OidcConfig, redirect_uri: String) -> Result<Self, String> {
        let http = HttpClient::new(cfg.ca_file.as_deref())?;
        Ok(Self {
            cfg,
            redirect_uri,
            http,
            discovery: tokio::sync::Mutex::new(None),
            pending: Pending::default(),
        })
    }

    /// Cached discovery document (re-fetched hourly, and after failures).
    async fn discovery(&self) -> Result<Discovery, String> {
        let now = cue_core::now_ms();
        let mut cached = self.discovery.lock().await;
        if let Some((d, at)) = cached.as_ref()
            && now - at < DISCOVERY_TTL_MS
        {
            return Ok(d.clone());
        }
        let url = format!("{}/.well-known/openid-configuration", self.cfg.issuer);
        let (status, body) = self.http.get(&url, None).await?;
        if status != 200 {
            return Err(format!("discovery returned HTTP {status}"));
        }
        let d = Discovery::parse(&String::from_utf8_lossy(&body), &self.cfg.issuer)?;
        *cached = Some((d.clone(), now));
        Ok(d)
    }

    /// Start a login: returns (state for the cookie, IdP URL to redirect to).
    pub async fn begin(&self, next: String) -> Result<(String, String), String> {
        let d = self.discovery().await?;
        let state = secret::random_hex(16);
        let nonce = secret::random_hex(16);
        let verifier = b64url_encode(secret::random_hex(32).as_bytes());
        let url = authorize_url(
            &d,
            &self.cfg,
            &self.redirect_uri,
            &state,
            &nonce,
            &pkce_challenge(&verifier),
        );
        self.pending.insert(
            state.clone(),
            PendingLogin {
                nonce,
                verifier,
                next,
                created_ms: cue_core::now_ms(),
            },
        );
        Ok((state, url))
    }

    /// Finish a login from the callback: exchange the code, check the ID
    /// token, return who logged in and where to send them.
    pub async fn finish(
        &self,
        state: &str,
        code: &str,
    ) -> Result<(OidcIdentity, String, String), String> {
        let p = self
            .pending
            .take(state, cue_core::now_ms())
            .ok_or("this login link expired or was already used; please try again")?;
        let d = self.discovery().await?;
        let (auth, body) = token_request(&self.cfg, &self.redirect_uri, code, &p.verifier);
        let (status, resp) = self
            .http
            .post_form(&d.token_endpoint, auth.as_deref(), &body)
            .await?;
        let tok: J = serde_json::from_slice(&resp)
            .map_err(|_| format!("token endpoint returned HTTP {status} with a non-JSON body"))?;
        if status != 200 {
            let err = tok
                .get("error_description")
                .or(tok.get("error"))
                .and_then(J::as_str)
                .unwrap_or("unknown error");
            return Err(format!("token endpoint refused the code: {err}"));
        }
        let id_token = tok
            .get("id_token")
            .and_then(J::as_str)
            .ok_or("token response has no id_token")?;
        let claims = decode_id_token(id_token)?;
        validate_claims(&claims, &self.cfg, &p.nonce, cue_core::now_ms() / 1000)?;
        // Some IdPs (Authelia by default) only put groups in userinfo.
        let access_token = tok.get("access_token").and_then(J::as_str);
        let userinfo = match (
            claims.contains_key(&self.cfg.groups_claim),
            &d.userinfo_endpoint,
            access_token,
        ) {
            (false, Some(ep), Some(at)) => {
                let (st, body) = self.http.get(ep, Some(&format!("Bearer {at}"))).await?;
                if st != 200 {
                    return Err(format!("userinfo returned HTTP {st}"));
                }
                match serde_json::from_slice(&body) {
                    Ok(J::Object(m)) => Some(m),
                    _ => return Err("userinfo is not a JSON object".into()),
                }
            }
            _ => None,
        };
        let id = extract_identity(&claims, userinfo.as_ref(), &self.cfg)?;
        Ok((id, p.next, id_token.to_string()))
    }

    /// RP-initiated logout URL at the IdP, if it advertises one. The user
    /// comes back to Cue's login page afterwards.
    pub async fn logout_url(&self, id_token: &str) -> Option<String> {
        if let Some(url) = &self.cfg.logout_url {
            return Some(url.clone());
        }
        let d = self.discovery().await.ok()?;
        let ep = d.end_session_endpoint?;
        let back = format!(
            "{}/login",
            self.redirect_uri
                .trim_end_matches("/api/v1/auth/oidc/callback")
        );
        let sep = if ep.contains('?') { '&' } else { '?' };
        Some(format!(
            "{ep}{sep}client_id={}&post_logout_redirect_uri={}&id_token_hint={}",
            form_encode(&self.cfg.client_id),
            form_encode(&back),
            form_encode(id_token)
        ))
    }
}

#[cfg(test)]
#[path = "oidc_tests.rs"]
mod tests;
