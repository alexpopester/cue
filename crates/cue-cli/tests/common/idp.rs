//! A fake OpenID provider for tests: discovery, token and userinfo
//! endpoints over plain HTTP on loopback. Tests register an authorization
//! code with the claims the ID token should carry.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

#[derive(Default)]
pub struct IdpState {
    /// code -> (ID token claims, userinfo response)
    pub codes: HashMap<String, (Value, Option<Value>)>,
    /// (Authorization header, form body) of each token request.
    pub token_requests: Vec<(Option<String>, String)>,
}

pub struct FakeIdp {
    pub issuer: String,
    pub state: Arc<Mutex<IdpState>>,
}

fn b64url(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, b)| a | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=c.len() {
            out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

pub fn jwt(claims: &Value) -> String {
    format!(
        "{}.{}.not-checked",
        b64url(br#"{"alg":"RS256","typ":"JWT"}"#),
        b64url(claims.to_string().as_bytes())
    )
}

impl FakeIdp {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(IdpState::default()));
        let (iss, st) = (issuer.clone(), state.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let (iss, st) = (iss.clone(), st.clone());
                std::thread::spawn(move || {
                    let _ = handle(conn, &iss, &st);
                });
            }
        });
        FakeIdp { issuer, state }
    }

    /// Standard valid claims for `user` answering `nonce`.
    pub fn claims(&self, user: &str, nonce: &str, groups: &[&str]) -> Value {
        json!({
            "iss": self.issuer,
            "aud": "cue",
            "sub": format!("sub-{user}"),
            "exp": 4_000_000_000u64,
            "iat": 1_700_000_000u64,
            "nonce": nonce,
            "preferred_username": user,
            "name": format!("{user} (SSO)"),
            "groups": groups,
        })
    }

    pub fn add_code(&self, code: &str, claims: Value) {
        self.state
            .lock()
            .unwrap()
            .codes
            .insert(code.into(), (claims, None));
    }
}

fn handle(conn: std::net::TcpStream, issuer: &str, st: &Mutex<IdpState>) -> std::io::Result<()> {
    let mut r = BufReader::new(conn.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, path) = (
        parts.next().unwrap_or(""),
        parts.next().unwrap_or("").to_string(),
    );
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        r.read_line(&mut h)?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    let body = String::from_utf8_lossy(&body).into_owned();

    let (status, resp) = match (method, path.as_str()) {
        ("GET", "/.well-known/openid-configuration") => (
            200,
            json!({
                "issuer": issuer,
                "authorization_endpoint": format!("{issuer}/authorize"),
                "token_endpoint": format!("{issuer}/token"),
                "userinfo_endpoint": format!("{issuer}/userinfo"),
                "end_session_endpoint": format!("{issuer}/logout"),
            }),
        ),
        ("POST", "/token") => {
            let mut s = st.lock().unwrap();
            s.token_requests
                .push((headers.get("authorization").cloned(), body.clone()));
            let code = body
                .split('&')
                .find_map(|kv| kv.strip_prefix("code="))
                .unwrap_or("")
                .to_string();
            let basic_ok =
                headers.get("authorization").map(String::as_str) == Some("Basic Y3VlOnMzY3JldA=="); // cue:s3cret
            let has_verifier = body.contains("code_verifier=");
            match s.codes.remove(&code) {
                Some((claims, _)) if basic_ok && has_verifier => (
                    200,
                    json!({"id_token": jwt(&claims), "access_token": format!("at-{code}"), "token_type": "Bearer"}),
                ),
                Some(_) => (401, json!({"error": "invalid_client"})),
                None => (
                    400,
                    json!({"error": "invalid_grant", "error_description": "unknown code"}),
                ),
            }
        }
        ("GET", "/userinfo") => {
            let s = st.lock().unwrap();
            let code = headers
                .get("authorization")
                .and_then(|a| a.strip_prefix("Bearer at-"))
                .unwrap_or("");
            match s.codes.get(&format!("userinfo:{code}")) {
                Some((ui, _)) => (200, ui.clone()),
                None => (401, json!({"error": "invalid_token"})),
            }
        }
        _ => (404, json!({"error": "not found"})),
    };
    let text = resp.to_string();
    let mut w = conn;
    write!(
        w,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    )?;
    w.flush()
}

impl FakeIdp {
    /// Register a userinfo response for the access token issued for `code`.
    pub fn add_userinfo(&self, code: &str, userinfo: Value) {
        self.state
            .lock()
            .unwrap()
            .codes
            .insert(format!("userinfo:{code}"), (userinfo, None));
    }
}
