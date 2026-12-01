//! End-to-end auth and authorization (DESIGN §10): the real binary, real
//! HTTP, users created through the CLI.

mod common;

use common::Env;
use serde_json::{Value, json};

const HELLO: &str = r#"
name = "Hello"
tags = ["demo"]
command = ["sh", "-c", "echo hello"]
"#;

const SLEEPY: &str = r#"
name = "Sleepy"
tags = ["demo"]
command = ["sh", "-c", "echo started; sleep 30"]
"#;

const OTHER: &str = r#"
name = "Other"
tags = ["internal"]
command = ["true"]
"#;

const LOCAL: &str = "[auth]\nmode = \"local\"\n";

const ACCESS: &str = r#"
[groups]
ops = ["alice"]

[[grant]]
groups = ["ops"]
tags = ["demo"]
permissions = ["view", "run", "view_runs:own", "stop_runs:own"]

[[grant]]
users = ["bob"]
scripts = ["*"]
permissions = ["view"]

[admins]
users = ["root"]
"#;

fn scripts() -> Vec<(&'static str, &'static str)> {
    vec![("hello", HELLO), ("sleepy", SLEEPY), ("other", OTHER)]
}

fn ids(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_string())
        .collect();
    out.sort();
    out
}

#[test]
fn local_login_session_and_csrf() {
    let env = Env::with(&scripts(), LOCAL, ACCESS);
    env.add_user("alice", "pw-alice-123");

    let info = env.get("/api/v1/auth/info").json();
    assert_eq!(info["mode"], "local");
    let r = env.get("/api/v1/scripts");
    assert_eq!(r.status, 401, "{}", r.body);
    assert_eq!(r.header("content-type"), Some("application/problem+json"));
    // The UI shell stays public so it can show the login page.
    assert_eq!(env.get("/").status, 200);

    let bad = env.post(
        "/api/v1/auth/login",
        json!({"username": "alice", "password": "nope"}),
    );
    assert_eq!(bad.status, 401);
    let unknown = env.post(
        "/api/v1/auth/login",
        json!({"username": "mallory", "password": "nope"}),
    );
    assert_eq!(unknown.status, 401);
    assert_eq!(
        bad.json()["detail"],
        unknown.json()["detail"],
        "no user enumeration"
    );

    let raw = env.post(
        "/api/v1/auth/login",
        json!({"username": "alice", "password": "pw-alice-123"}),
    );
    let cookie = raw.header("set-cookie").unwrap().to_string();
    assert!(cookie.starts_with("cue_session="), "{cookie}");
    assert!(
        cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax"),
        "{cookie}"
    );
    assert!(cookie.contains("Path=/"), "{cookie}");

    let s = env.login("alice", "pw-alice-123");
    let me = env.as_session(&s, "GET", "/api/v1/me", None).json();
    assert_eq!(me["user"], "alice");
    assert_eq!(me["admin"], false);
    assert!(me["groups"].as_array().unwrap().contains(&json!("ops")));

    // State-changing requests with a cookie need the CSRF header.
    let no_csrf = env.request(
        "POST",
        "/api/v1/runs",
        Some(&json!({"script": "hello"}).to_string()),
        &[("Cookie", &s.cookie)],
    );
    assert_eq!(no_csrf.status, 403, "{}", no_csrf.body);
    let ok = env.as_session(&s, "POST", "/api/v1/runs", Some(json!({"script": "hello"})));
    assert_eq!(ok.status, 201, "{}", ok.body);
    assert_eq!(ok.json()["user"], "alice");

    // Sessions are listed and logout ends the session.
    let sessions = env
        .as_session(&s, "GET", "/api/v1/me/sessions", None)
        .json();
    assert!(sessions["items"].as_array().unwrap().len() >= 2);
    let out = env.as_session(&s, "POST", "/api/v1/auth/logout", None);
    assert_eq!(out.status, 204, "{}", out.body);
    assert_eq!(env.as_session(&s, "GET", "/api/v1/me", None).status, 401);
}

#[test]
fn permissions_are_enforced() {
    let env = Env::with(&scripts(), LOCAL, ACCESS);
    for u in ["alice", "bob", "root", "eve"] {
        env.add_user(u, &format!("pw-{u}-123"));
    }
    let alice = env.login("alice", "pw-alice-123");
    let bob = env.login("bob", "pw-bob-123");
    let root = env.login("root", "pw-root-123");
    let eve = env.login("eve", "pw-eve-123");

    // Catalog is filtered by `view`.
    let cat = |s| ids(&env.as_session(s, "GET", "/api/v1/scripts", None).json());
    assert_eq!(cat(&alice), vec!["hello", "sleepy"]);
    assert_eq!(cat(&bob), vec!["hello", "other", "sleepy"]);
    assert_eq!(cat(&root), vec!["hello", "other", "sleepy"]);
    assert!(cat(&eve).is_empty(), "deny by default");

    // Hidden scripts look like missing ones.
    assert_eq!(
        env.as_session(&alice, "GET", "/api/v1/scripts/other", None)
            .status,
        404
    );
    let detail = env
        .as_session(&alice, "GET", "/api/v1/scripts/hello", None)
        .json();
    let perms: Vec<&str> = detail["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    assert!(
        perms.contains(&"run") && !perms.contains(&"view_runs:all"),
        "{perms:?}"
    );

    // Running needs `run`; resolving (which may execute commands) too.
    let run = |s, script: &str| {
        env.as_session(s, "POST", "/api/v1/runs", Some(json!({"script": script})))
    };
    assert_eq!(run(&alice, "other").status, 404);
    assert_eq!(run(&bob, "hello").status, 403);
    assert_eq!(
        env.as_session(
            &bob,
            "POST",
            "/api/v1/scripts/hello/resolve",
            Some(json!({}))
        )
        .status,
        403
    );
    let r = run(&alice, "sleepy");
    assert_eq!(r.status, 201, "{}", r.body);
    let run_id = r.json()["id"].as_str().unwrap().to_string();
    let run_path = format!("/api/v1/runs/{run_id}");

    // Run visibility: own runs for alice, nothing for bob, everything for root.
    assert_eq!(
        ids(&env.as_session(&alice, "GET", "/api/v1/runs", None).json()),
        vec![run_id.clone()]
    );
    assert!(ids(&env.as_session(&bob, "GET", "/api/v1/runs", None).json()).is_empty());
    assert_eq!(env.as_session(&bob, "GET", &run_path, None).status, 404);
    assert_eq!(
        env.as_session(&bob, "GET", &format!("{run_path}/output"), None)
            .status,
        404
    );
    assert_eq!(
        ids(&env.as_session(&root, "GET", "/api/v1/runs", None).json()),
        vec![run_id.clone()]
    );
    let view = env.as_session(&alice, "GET", &run_path, None).json();
    assert_eq!(view["can_stop"], true);

    // Stopping: bob can't (can't even see it); alice can stop her own.
    assert_eq!(
        env.as_session(&bob, "POST", &format!("{run_path}/stop"), None)
            .status,
        404
    );
    let stop = env.as_session(&alice, "POST", &format!("{run_path}/stop"), None);
    assert_eq!(stop.status, 202, "{}", stop.body);

    // Admin endpoints.
    assert_eq!(
        env.as_session(&alice, "GET", "/api/v1/admin/config", None)
            .status,
        403
    );
    assert_eq!(
        env.as_session(&root, "GET", "/api/v1/admin/config", None)
            .status,
        200
    );
    let audit = env
        .as_session(&root, "GET", "/api/v1/admin/audit", None)
        .json();
    let actions: Vec<&str> = audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["action"].as_str().unwrap())
        .collect();
    for a in ["login", "run.create", "run.stop"] {
        assert!(actions.contains(&a), "{a} missing from {actions:?}");
    }
    let users = env
        .as_session(&root, "GET", "/api/v1/admin/users", None)
        .json();
    assert_eq!(users["items"].as_array().unwrap().len(), 4);
}

#[test]
fn personal_and_service_tokens() {
    let env = Env::with(&scripts(), LOCAL, ACCESS);
    env.add_user("alice", "pw-alice-123");
    let alice = env.login("alice", "pw-alice-123");

    let created = env.as_session(
        &alice,
        "POST",
        "/api/v1/me/tokens",
        Some(json!({"name": "laptop", "expires_days": 7})),
    );
    assert_eq!(created.status, 201, "{}", created.body);
    let c = created.json();
    let token = c["token"].as_str().unwrap().to_string();
    let token_id = c["id"].as_str().unwrap().to_string();
    assert!(token.starts_with("cue_"));

    // Tokens act as their owner and don't need CSRF.
    let me = env.as_token(&token, "GET", "/api/v1/me", None).json();
    assert_eq!(me["user"], "alice");
    let r = env.as_token(
        &token,
        "POST",
        "/api/v1/runs",
        Some(json!({"script": "hello"})),
    );
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.json()["trigger"], "api");
    // Listing never shows the secret.
    let list = env.as_session(&alice, "GET", "/api/v1/me/tokens", None);
    assert!(!list.body.contains(&token));
    assert_eq!(list.json()["items"][0]["name"], "laptop");
    // Too-long expiry is refused.
    let long = env.as_session(
        &alice,
        "POST",
        "/api/v1/me/tokens",
        Some(json!({"name": "forever", "expires_days": 100000})),
    );
    assert_eq!(long.status, 422);

    let del = env.as_session(
        &alice,
        "DELETE",
        &format!("/api/v1/me/tokens/{token_id}"),
        None,
    );
    assert_eq!(del.status, 204, "{}", del.body);
    assert_eq!(env.as_token(&token, "GET", "/api/v1/me", None).status, 401);
    assert_eq!(
        env.as_token("cue_00000000_nope", "GET", "/api/v1/me", None)
            .status,
        401
    );

    // Service tokens come from the CLI and are limited to their scope.
    let (ok, out, err) = env.cli(
        &[
            "token",
            "create",
            "--service",
            "--name",
            "ci",
            "--scripts",
            "hello",
            "--perms",
            "view,run",
        ],
        "",
    );
    assert!(ok, "{err}");
    let svc = out.trim().to_string();
    assert!(svc.starts_with("cue_"), "{out}");
    assert_eq!(
        ids(&env.as_token(&svc, "GET", "/api/v1/scripts", None).json()),
        vec!["hello"]
    );
    let r = env.as_token(
        &svc,
        "POST",
        "/api/v1/runs",
        Some(json!({"script": "hello"})),
    );
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.json()["user"], "service:ci");
    assert_eq!(
        env.as_token(
            &svc,
            "POST",
            "/api/v1/runs",
            Some(json!({"script": "sleepy"}))
        )
        .status,
        404
    );
    let (ok, out, _) = env.cli(&["token", "list"], "");
    assert!(ok && out.contains("ci") && out.contains("laptop"), "{out}");
}

#[test]
fn disabled_users_lose_access() {
    let env = Env::with(&scripts(), LOCAL, ACCESS);
    env.add_user("alice", "pw-alice-123");
    let s = env.login("alice", "pw-alice-123");
    let (ok, _, err) = env.cli(&["user", "disable", "alice"], "");
    assert!(ok, "{err}");
    assert_eq!(env.as_session(&s, "GET", "/api/v1/me", None).status, 401);
    let r = env.post(
        "/api/v1/auth/login",
        json!({"username": "alice", "password": "pw-alice-123"}),
    );
    assert_eq!(r.status, 401);
    let (ok, _, _) = env.cli(&["user", "enable", "alice"], "");
    assert!(ok);
    env.login("alice", "pw-alice-123");
    let (ok, _, _) = env.cli(&["user", "passwd", "alice"], "new-password-1\n");
    assert!(ok);
    env.login("alice", "new-password-1");
    let (ok, out, _) = env.cli(&["user", "list"], "");
    assert!(ok && out.contains("alice"), "{out}");
}

#[test]
fn repeated_failures_are_rate_limited() {
    let env = Env::with(&scripts(), LOCAL, ACCESS);
    env.add_user("alice", "pw-alice-123");
    for _ in 0..5 {
        let r = env.post(
            "/api/v1/auth/login",
            json!({"username": "alice", "password": "x"}),
        );
        assert_eq!(r.status, 401);
    }
    let r = env.post(
        "/api/v1/auth/login",
        json!({"username": "alice", "password": "pw-alice-123"}),
    );
    assert_eq!(r.status, 429, "{}", r.body);
}

#[test]
fn proxy_mode_trusts_headers_only_from_trusted_peers() {
    let trusted = "[auth]\nmode = \"proxy\"\n[auth.proxy]\ntrusted_proxies = [\"127.0.0.1/32\"]\n";
    let env = Env::with(&scripts(), trusted, ACCESS);
    assert_eq!(env.get("/api/v1/auth/info").json()["mode"], "proxy");
    assert_eq!(env.get("/api/v1/scripts").status, 401);
    let as_carol = |path: &str| {
        env.request(
            "GET",
            path,
            None,
            &[
                ("X-Forwarded-User", "carol"),
                ("X-Forwarded-Groups", "ops, viewers"),
            ],
        )
    };
    assert_eq!(
        ids(&as_carol("/api/v1/scripts").json()),
        vec!["hello", "sleepy"]
    );
    let me = as_carol("/api/v1/me").json();
    assert_eq!(me["user"], "carol");
    assert!(me["groups"].as_array().unwrap().contains(&json!("viewers")));
    // Header-authenticated requests are safe from CSRF only if the proxy
    // handles cookies, so POSTs still need a same-origin signal.
    let post = env.request(
        "POST",
        "/api/v1/runs",
        Some(&json!({"script": "hello"}).to_string()),
        &[
            ("X-Forwarded-User", "carol"),
            ("X-Forwarded-Groups", "ops"),
            ("X-CSRF-Token", "1"),
        ],
    );
    assert_eq!(post.status, 201, "{}", post.body);
    drop(env);

    let untrusted = "[auth]\nmode = \"proxy\"\n[auth.proxy]\ntrusted_proxies = [\"10.0.0.0/8\"]\n";
    let env = Env::with(&scripts(), untrusted, ACCESS);
    let r = env.request(
        "GET",
        "/api/v1/scripts",
        None,
        &[("X-Forwarded-User", "root")],
    );
    assert_eq!(r.status, 401, "headers from untrusted peers are ignored");
}

#[test]
fn none_mode_is_anonymous_admin() {
    let env = Env::new(&scripts());
    assert_eq!(env.get("/api/v1/auth/info").json()["mode"], "none");
    let me = env.get("/api/v1/me").json();
    assert_eq!(me["user"], "anonymous");
    assert_eq!(me["admin"], true);
    assert_eq!(ids(&env.get("/api/v1/scripts").json()).len(), 3);
}

#[test]
fn validate_checks_access_toml() {
    let env = Env::with(&scripts(), LOCAL, ACCESS);
    std::fs::write(
        env.config_dir().join("access.toml"),
        "[[grant]]\nusers=[\"a\"]\nscripts=[\"*\"]\npermissions=[\"fly\"]\n",
    )
    .unwrap();
    let (ok, _, err) = env.cli(&["validate"], "");
    assert!(!ok);
    assert!(err.contains("access.toml") && err.contains("fly"), "{err}");
}

#[cfg(not(feature = "oidc"))]
#[test]
fn oidc_mode_needs_the_feature() {
    let dir = std::env::temp_dir().join(format!("cue-nooidc-{}", cue_core::ids::RunId::new()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("server.toml"),
        format!(
            "data_dir = \"{}\"\npublic_url = \"http://cue.test\"\n[auth]\nmode = \"oidc\"\n[auth.oidc]\nissuer = \"http://127.0.0.1:9\"\nclient_id = \"cue\"\nclient_secret = \"x\"\n",
            dir.join("data").display()
        ),
    )
    .unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cue"))
        .args(["serve", "--listen", "127.0.0.1:0", "--config"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("--features oidc"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn backup_while_running_and_restore() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::with(&[], "[auth]\nmode = \"local\"\n", "");
    env.add_user("alice", "pw-alice-1234");
    let dest = env.config_dir().join("backup.db");
    let dest_s = dest.to_str().unwrap();
    let (ok, out, err) = env.cli(&["backup", dest_s], "");
    assert!(ok, "{err}");
    assert!(out.contains("backup.db"), "{out}");
    assert_eq!(
        std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // Never overwrites.
    let (ok, _, err) = env.cli(&["backup", dest_s], "");
    assert!(!ok);
    assert!(err.contains("exists"), "{err}");

    // Restore: the backup is a complete database.
    let restored = tempfile_dir();
    std::fs::create_dir_all(restored.join("data")).unwrap();
    std::fs::copy(&dest, restored.join("data/cue.db")).unwrap();
    std::fs::write(
        restored.join("server.toml"),
        format!(
            "data_dir = \"{}/data\"\n[auth]\nmode = \"local\"\n",
            restored.display()
        ),
    )
    .unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cue"))
        .args(["user", "list", "--json", "--config"])
        .arg(&restored)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("alice"));
    let _ = std::fs::remove_dir_all(&restored);
}

fn tempfile_dir() -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "cue-restore-{}-{}",
        std::process::id(),
        cue_core::now_ms()
    ));
    std::fs::create_dir_all(&p).unwrap();
    p
}
