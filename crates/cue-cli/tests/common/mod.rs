//! Test harness: runs the real `cue` binary against a temp config/data dir
//! and talks plain HTTP/1.1 to it (no client dependency).
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

pub mod idp;
pub mod receiver;
pub mod wsclient;

pub struct Env {
    pub root: PathBuf,
    pub port: u16,
    server: Option<Child>,
}

pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.body))
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

impl Env {
    pub fn new(scripts: &[(&str, &str)]) -> Self {
        Self::with(scripts, "", "")
    }

    /// `server_extra` is appended to server.toml (e.g. an `[auth]` table);
    /// `access` becomes access.toml.
    pub fn with(scripts: &[(&str, &str)], server_extra: &str, access: &str) -> Self {
        let root = std::env::temp_dir().join(format!("cue-e2e-{}", cue_core::ids::RunId::new()));
        std::fs::create_dir_all(root.join("config/scripts")).unwrap();
        for (name, body) in scripts {
            std::fs::write(
                root.join("config/scripts").join(format!("{name}.toml")),
                body,
            )
            .unwrap();
        }
        std::fs::write(
            root.join("config/server.toml"),
            format!(
                "data_dir = \"{}\"\nrunner.max_concurrent = 4\n{server_extra}\n",
                root.join("data").display()
            ),
        )
        .unwrap();
        if !access.is_empty() {
            std::fs::write(root.join("config/access.toml"), access).unwrap();
        }
        let mut env = Env {
            root,
            port: 0,
            server: None,
        };
        env.start();
        env
    }

    pub fn config_dir(&self) -> PathBuf {
        self.root.join("config")
    }

    pub fn data_dir(&self) -> PathBuf {
        self.root.join("data")
    }

    /// Start the server. The first start binds port 0 and reads the real port
    /// from the log (pre-picking a free port races with parallel tests); a
    /// restart reuses the same port.
    pub fn start(&mut self) {
        let log_path = self.root.join("server.log");
        let log_len = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0) as usize;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_cue"))
            .args(["serve", "--config"])
            .arg(self.config_dir())
            .args(["--listen", &format!("127.0.0.1:{}", self.port)])
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        self.server = Some(child);
        // Generous: this detects hangs, not slowness. Freshly linked debug binaries
        // on a busy disk can take a while to exec (see git log).
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            let log = std::fs::read_to_string(&log_path).unwrap_or_default();
            let fresh = log.get(log_len..).unwrap_or("");
            if let Some(rest) = fresh.split("listening on http://127.0.0.1:").nth(1) {
                self.port = rest.lines().next().unwrap().trim().parse().unwrap();
                return;
            }
            if let Some(Ok(Some(status))) = self.server.as_mut().map(|c| c.try_wait()) {
                panic!("server exited with {status}; log:\n{log}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let pid = self.server.as_ref().map(|c| c.id()).unwrap_or(0);
        let proc =
            |f: &str| std::fs::read_to_string(format!("/proc/{pid}/{f}")).unwrap_or_default();
        let threads: Vec<String> = std::fs::read_dir(format!("/proc/{pid}/task"))
            .map(|d| {
                d.flatten()
                    .map(|t| {
                        let p = t.path();
                        let r = |f: &str| std::fs::read_to_string(p.join(f)).unwrap_or_default();
                        format!(
                            "{} {} wchan={}",
                            r("comm").trim(),
                            r("stat").split(' ').nth(2).unwrap_or("?"),
                            r("wchan")
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        panic!(
            "server did not start (pid {pid}); threads: {threads:?}; cmdline: {:?}; log:\n{}",
            proc("cmdline"),
            std::fs::read_to_string(&log_path).unwrap_or_default()
        );
    }

    /// SIGKILL the server (no graceful shutdown), like a crash or OOM kill.
    pub fn crash(&mut self) {
        if let Some(mut c) = self.server.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    pub fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        extra: &[(&str, &str)],
    ) -> Resp {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let body = body.unwrap_or("");
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        );
        if !body.is_empty() {
            req += "Content-Type: application/json\r\n";
        }
        for (k, v) in extra {
            req += &format!("{k}: {v}\r\n");
        }
        req += "\r\n";
        req += body;
        s.write_all(req.as_bytes()).unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
        parse_response(&raw)
    }

    pub fn get(&self, path: &str) -> Resp {
        self.request("GET", path, None, &[])
    }

    pub fn post(&self, path: &str, body: Value) -> Resp {
        self.request("POST", path, Some(&body.to_string()), &[])
    }

    pub fn start_run(&self, script: &str, params: Value) -> String {
        let r = self.post(
            "/api/v1/runs",
            serde_json::json!({"script": script, "params": params}),
        );
        assert_eq!(r.status, 201, "{}", r.body);
        r.json()["id"].as_str().unwrap().to_string()
    }

    pub fn run(&self, id: &str) -> Value {
        self.get(&format!("/api/v1/runs/{id}")).json()
    }

    pub fn wait_state(&self, id: &str, pred: impl Fn(&str) -> bool, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let run = self.run(id);
            if pred(run["state"].as_str().unwrap_or("")) {
                return run;
            }
            if Instant::now() > deadline {
                panic!(
                    "run {id} stuck in {}; server log:\n{}",
                    run["state"],
                    self.log()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn wait_done(&self, id: &str) -> Value {
        self.wait_state(
            id,
            |s| !matches!(s, "queued" | "starting" | "running" | "pending"),
            Duration::from_secs(20),
        )
    }

    pub fn output(&self, id: &str) -> String {
        self.get(&format!("/api/v1/runs/{id}/output")).body
    }

    pub fn run_dir(&self, id: &str) -> PathBuf {
        self.data_dir().join("runs").join(id)
    }

    /// Run `cue <args> --config <dir>` with `stdin`; returns (success, stdout, stderr).
    pub fn cli(&self, args: &[&str], stdin: &str) -> (bool, String, String) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_cue"))
            .args(args)
            .arg("--config")
            .arg(self.config_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    pub fn add_user(&self, name: &str, password: &str) {
        let (ok, _, err) = self.cli(&["user", "add", name], &format!("{password}\n"));
        assert!(ok, "user add failed: {err}");
    }

    /// Log in with a password; panics on failure.
    pub fn login(&self, user: &str, password: &str) -> Session {
        let r = self.post(
            "/api/v1/auth/login",
            serde_json::json!({"username": user, "password": password}),
        );
        assert_eq!(r.status, 200, "login {user}: {}", r.body);
        let cookie = r
            .header("set-cookie")
            .expect("set-cookie")
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let csrf = r.json()["csrf"].as_str().expect("csrf").to_string();
        Session { cookie, csrf }
    }

    /// Request as a session (cookie + CSRF header).
    pub fn as_session(&self, s: &Session, method: &str, path: &str, body: Option<Value>) -> Resp {
        let body = body.map(|b| b.to_string());
        self.request(
            method,
            path,
            body.as_deref(),
            &[("Cookie", &s.cookie), ("X-CSRF-Token", &s.csrf)],
        )
    }

    /// Request with `Authorization: Bearer <token>`.
    pub fn as_token(&self, token: &str, method: &str, path: &str, body: Option<Value>) -> Resp {
        let body = body.map(|b| b.to_string());
        let auth = format!("Bearer {token}");
        self.request(method, path, body.as_deref(), &[("Authorization", &auth)])
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.root.join("server.log")).unwrap_or_default()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.crash();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn parse_response(raw: &[u8]) -> Resp {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("header end");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| {
            l.split_once(':')
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        })
        .collect();
    let mut body = raw[split + 4..].to_vec();
    let chunked = headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.contains("chunked"));
    if chunked {
        body = dechunk(&body);
    }
    Resp {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(nl) = b.windows(2).position(|w| w == b"\r\n") {
        let size = usize::from_str_radix(String::from_utf8_lossy(&b[..nl]).trim(), 16).unwrap_or(0);
        if size == 0 || b.len() < nl + 2 + size {
            break;
        }
        out.extend_from_slice(&b[nl + 2..nl + 2 + size]);
        b = &b[nl + 2 + size + 2..];
    }
    out
}

/// Parse an SSE body into (event, id, data) triples.
pub fn sse_events(body: &str) -> Vec<(String, Option<String>, String)> {
    body.split("\n\n")
        .filter(|b| !b.trim().is_empty())
        .filter_map(|block| {
            let mut ev = "message".to_string();
            let mut id = None;
            let mut data = Vec::new();
            for line in block.lines() {
                if let Some(v) = line.strip_prefix("event:") {
                    ev = v.trim().into();
                } else if let Some(v) = line.strip_prefix("id:") {
                    id = Some(v.trim().into());
                } else if let Some(v) = line.strip_prefix("data:") {
                    data.push(v.strip_prefix(' ').unwrap_or(v).to_string());
                } else if line.starts_with(':') {
                    return None;
                }
            }
            Some((ev, id, data.join("\n")))
        })
        .collect()
}

pub fn files_containing(dir: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut hits = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return hits;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            hits.extend(files_containing(&p, needle));
        } else if let Ok(b) = std::fs::read(&p)
            && b.windows(needle.len()).any(|w| w == needle)
        {
            hits.push(p);
        }
    }
    hits
}

#[derive(Clone, Debug)]
pub struct Session {
    /// `cue_session=...`
    pub cookie: String,
    pub csrf: String,
}
