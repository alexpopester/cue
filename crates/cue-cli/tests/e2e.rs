//! End-to-end: the real `cue` binary, real supervisors, real HTTP.

mod common;

use std::time::{Duration, Instant};

use common::{Env, files_containing, sse_events};
use serde_json::json;

const HELLO: &str = r#"
name = "Hello"
description = "Greets someone"
tags = ["demo"]
command = ["sh", "-c", "echo \"hello, $1\"; echo warn >&2", "_", "{who}"]
[[params]]
name = "who"
type = "text"
default = "world"
required = true
"#;

const SLEEPY: &str = r#"
name = "Sleepy"
command = ["sh", "-c", "echo started; sleep 30"]
"#;

const SECRET: &str = r#"
name = "Secret"
command = ["sh", "-c", "echo \"token is $TOKEN\"; echo \"arg is $1\"", "_", "{token}"]
env = { TOKEN = "{token}" }
[[params]]
name = "token"
type = "secret"
required = true
"#;

const SERIAL: &str = r#"
name = "Serial"
command = ["sh", "-c", "sleep 0.4; echo done"]
max_concurrent = 1
"#;

const EXCLUSIVE: &str = r#"
name = "Exclusive"
command = ["sh", "-c", "sleep 2"]
max_concurrent = 1
on_limit = "reject"
"#;

const COUNTER: &str = r#"
name = "Counter"
command = ["sh", "-c", "i=1; while [ $i -le 20 ]; do echo line-$i; i=$((i+1)); sleep 0.1; done"]
"#;

#[test]
fn catalog_detail_and_config_status() {
    let env = Env::new(&[("hello", HELLO), ("broken", "name = ")]);
    let list = env.get("/api/v1/scripts").json();
    let ids: Vec<_> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["hello"]);

    let detail = env.get("/api/v1/scripts/hello").json();
    assert_eq!(detail["name"], "Hello");
    assert_eq!(detail["params"][0]["name"], "who");
    assert_eq!(detail["params"][0]["type"], "text");
    assert_eq!(detail["params"][0]["default"], "world");

    assert_eq!(env.get("/api/v1/scripts/nope").status, 404);
    let status = env.get("/api/v1/admin/config").json();
    assert_eq!(status["errors"].as_array().unwrap().len(), 1);
    assert!(
        status["errors"][0]["file"]
            .as_str()
            .unwrap()
            .ends_with("broken.toml")
    );
}

#[test]
fn resolve_endpoint_previews_command() {
    let env = Env::new(&[("hello", HELLO)]);
    let r = env
        .post(
            "/api/v1/scripts/hello/resolve",
            json!({"values": {"who": "Ada"}}),
        )
        .json();
    assert_eq!(
        r["preview"],
        json!(["sh", "-c", "echo \"hello, $1\"; echo warn >&2", "_", "Ada"])
    );
    assert_eq!(r["fields"]["who"]["value"], "Ada");
    assert!(r["errors"].as_object().unwrap().is_empty());
}

#[test]
fn full_run_lifecycle_with_output_and_history() {
    let env = Env::new(&[("hello", HELLO)]);
    let id = env.start_run("hello", json!({"who": "Ada"}));
    let run = env.wait_done(&id);
    assert_eq!(run["state"], "succeeded", "{run}");
    assert_eq!(run["exit_code"], 0);
    assert_eq!(run["params"]["who"], "Ada");
    assert_eq!(run["script_name"], "Hello");
    assert!(run["started_at"].as_i64().unwrap() <= run["ended_at"].as_i64().unwrap());

    let out = env.output(&id);
    assert!(out.contains("hello, Ada\n"), "{out}");
    assert!(out.contains("warn\n"));

    let sse = env.request(
        "GET",
        &format!("/api/v1/runs/{id}/output"),
        None,
        &[("Accept", "text/event-stream")],
    );
    assert!(
        sse.header("content-type")
            .unwrap()
            .starts_with("text/event-stream")
    );
    let events = sse_events(&sse.body);
    let outputs: Vec<_> = events.iter().filter(|e| e.0 == "output").collect();
    assert!(
        outputs.iter().any(|e| e.2.contains("hello, Ada")),
        "{events:?}"
    );
    assert!(outputs.iter().any(|e| e.2.contains("\"stderr\"")));
    let end = events.last().unwrap();
    assert_eq!(end.0, "end");
    assert!(end.2.contains("\"succeeded\""));

    let hist = env.get("/api/v1/runs?script=hello").json();
    assert_eq!(hist["items"][0]["id"], id.as_str());
}

#[test]
fn sse_resumes_from_last_event_id() {
    let env = Env::new(&[("counter", COUNTER)]);
    let id = env.start_run("counter", json!({}));
    env.wait_done(&id);
    let all = env.request(
        "GET",
        &format!("/api/v1/runs/{id}/output"),
        None,
        &[("Accept", "text/event-stream")],
    );
    let events = sse_events(&all.body);
    let first = events.iter().find(|e| e.0 == "output").unwrap();
    let resume_at = first.1.clone().unwrap();
    let rest = env.request(
        "GET",
        &format!("/api/v1/runs/{id}/output"),
        None,
        &[
            ("Accept", "text/event-stream"),
            ("Last-Event-ID", &resume_at),
        ],
    );
    let text: String = sse_events(&rest.body)
        .iter()
        .filter(|e| e.0 == "output")
        .map(|e| e.2.clone())
        .collect();
    assert!(
        !text.contains("line-1\\n"),
        "resumed stream repeated the first frame: {text}"
    );
    assert!(text.contains("line-20"));
}

#[test]
fn live_sse_streams_while_running() {
    let env = Env::new(&[("counter", COUNTER)]);
    let id = env.start_run("counter", json!({}));
    // Connect immediately: the stream must follow the run to completion.
    let sse = env.request(
        "GET",
        &format!("/api/v1/runs/{id}/output"),
        None,
        &[("Accept", "text/event-stream")],
    );
    let events = sse_events(&sse.body);
    let text: String = events
        .iter()
        .filter(|e| e.0 == "output")
        .map(|e| e.2.clone())
        .collect();
    for i in [1, 10, 20] {
        assert!(
            text.contains(&format!("line-{i}\\n")),
            "missing line-{i}: {text}"
        );
    }
    assert_eq!(events.last().unwrap().0, "end");
}

#[test]
fn invalid_input_is_a_422_problem() {
    let env = Env::new(&[("hello", HELLO), ("secret", SECRET)]);
    let r = env.post("/api/v1/runs", json!({"script": "secret", "params": {}}));
    assert_eq!(r.status, 422);
    assert!(
        r.header("content-type")
            .unwrap()
            .starts_with("application/problem+json")
    );
    assert_eq!(r.json()["errors"]["token"], "required");
    assert_eq!(
        env.post("/api/v1/runs", json!({"script": "nope", "params": {}}))
            .status,
        404
    );
    assert_eq!(env.post("/api/v1/runs", json!({"oops": 1})).status, 422);
    assert_eq!(env.get("/api/v1/runs/not-an-id").status, 404);
}

#[test]
fn stop_and_kill() {
    let env = Env::new(&[("sleepy", SLEEPY)]);
    let id = env.start_run("sleepy", json!({}));
    env.wait_state(&id, |s| s == "running", Duration::from_secs(5));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !env.output(&id).contains("started") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let r = env.post(&format!("/api/v1/runs/{id}/stop"), json!({}));
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(env.wait_done(&id)["state"], "stopped");

    let id2 = env.start_run("sleepy", json!({}));
    env.wait_state(&id2, |s| s == "running", Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        env.post(&format!("/api/v1/runs/{id2}/kill"), json!({}))
            .status,
        202
    );
    assert_eq!(env.wait_done(&id2)["state"], "killed");

    // Stopping a finished run is a conflict.
    assert_eq!(
        env.post(&format!("/api/v1/runs/{id}/stop"), json!({}))
            .status,
        409
    );
}

#[test]
fn secrets_never_reach_disk_api_or_output() {
    let env = Env::new(&[("secret", SECRET)]);
    let id = env.start_run("secret", json!({"token": "hunter2-xyz"}));
    let run = env.wait_done(&id);
    assert_eq!(run["state"], "succeeded");
    let out = env.output(&id);
    assert!(out.contains("token is ••••"), "{out}");
    assert!(out.contains("arg is ••••"));
    let api = env.get(&format!("/api/v1/runs/{id}")).body;
    assert!(!api.contains("hunter2-xyz"), "{api}");
    assert!(!env.get("/api/v1/runs").body.contains("hunter2-xyz"));
    let leaks = files_containing(&env.data_dir(), b"hunter2-xyz");
    assert!(leaks.is_empty(), "secret found on disk in {leaks:?}");
}

#[test]
fn per_script_limit_queues_then_runs_in_order() {
    let env = Env::new(&[("serial", SERIAL)]);
    let a = env.start_run("serial", json!({}));
    let b = env.start_run("serial", json!({}));
    assert_eq!(env.run(&b)["state"], "queued");
    let ra = env.wait_done(&a);
    let rb = env.wait_done(&b);
    assert_eq!(ra["state"], "succeeded");
    assert_eq!(rb["state"], "succeeded");
    assert!(rb["started_at"].as_i64().unwrap() >= ra["ended_at"].as_i64().unwrap());
}

#[test]
fn queued_runs_can_be_cancelled() {
    let env = Env::new(&[("serial", SERIAL)]);
    let _a = env.start_run("serial", json!({}));
    let b = env.start_run("serial", json!({}));
    assert_eq!(
        env.post(&format!("/api/v1/runs/{b}/stop"), json!({}))
            .status,
        202
    );
    assert_eq!(env.run(&b)["state"], "cancelled");
}

#[test]
fn reject_limit_returns_409() {
    let env = Env::new(&[("exclusive", EXCLUSIVE)]);
    env.start_run("exclusive", json!({}));
    let r = env.post("/api/v1/runs", json!({"script": "exclusive", "params": {}}));
    assert_eq!(r.status, 409, "{}", r.body);
}

#[test]
fn runs_survive_a_server_crash() {
    let mut env = Env::new(&[("counter", COUNTER)]);
    let id = env.start_run("counter", json!({}));
    env.wait_state(&id, |s| s == "running", Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(400));
    env.crash();

    // The supervisor keeps writing while the server is down.
    let log = env.run_dir(&id).join("output.log");
    let before = std::fs::metadata(&log).unwrap().len();
    std::thread::sleep(Duration::from_millis(500));
    let after = std::fs::metadata(&log).unwrap().len();
    assert!(after > before, "output stopped growing after server crash");

    env.start();
    let run = env.wait_done(&id);
    assert_eq!(run["state"], "succeeded", "{run}");
    let out = env.output(&id);
    for i in 1..=20 {
        assert!(out.contains(&format!("line-{i}\n")), "missing line-{i}");
    }
}

#[test]
fn runs_whose_supervisor_dies_with_the_server_are_marked_lost() {
    let mut env = Env::new(&[("sleepy", SLEEPY)]);
    let id = env.start_run("sleepy", json!({}));
    env.wait_state(&id, |s| s == "running", Duration::from_secs(5));
    let pid_file = env.run_dir(&id).join("supervisor.pid");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pid_file.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    env.crash();
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Simulate host trouble: the supervisor dies without writing exit.json.
    std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    env.start();
    assert_eq!(env.wait_done(&id)["state"], "lost");
}

#[test]
fn spa_fallback_and_api_404s() {
    let env = Env::new(&[("hello", HELLO)]);
    let page = env.get("/scripts/hello");
    assert_eq!(page.status, 200);
    assert!(
        page.header("content-type")
            .unwrap()
            .starts_with("text/html")
    );
    let missing = env.get("/api/v1/nope");
    assert_eq!(missing.status, 404);
    assert!(missing.header("content-type").unwrap().contains("json"));
    let spec = env.get("/api/v1/openapi.json").json();
    assert_eq!(spec["openapi"], "3.1.0");
}

#[test]
fn validate_command_reports_errors_with_exit_code() {
    let env = Env::new(&[("hello", HELLO)]);
    let ok = std::process::Command::new(env!("CARGO_BIN_EXE_cue"))
        .args(["validate", "--config"])
        .arg(env.config_dir())
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );

    std::fs::write(
        env.config_dir().join("scripts/bad.toml"),
        "name = \"x\"\ncommand = [\"{nope}\"]",
    )
    .unwrap();
    let bad = std::process::Command::new(env!("CARGO_BIN_EXE_cue"))
        .args(["validate", "--config"])
        .arg(env.config_dir())
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(
        stderr.contains("bad.toml") && stderr.contains("unknown parameter"),
        "{stderr}"
    );
}

#[test]
fn config_hot_reload_picks_up_new_scripts() {
    let env = Env::new(&[("hello", HELLO)]);
    std::fs::write(env.config_dir().join("scripts/sleepy.toml"), SLEEPY).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let list = env.get("/api/v1/scripts").json();
        if list["items"].as_array().unwrap().len() == 2 {
            break;
        }
        assert!(Instant::now() < deadline, "new script never appeared");
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn embedded_ui_assets_are_served_with_cache_headers() {
    let env = Env::new(&[("hello", HELLO)]);
    let index = env.get("/");
    assert_eq!(index.status, 200);
    let Some(start) = index.body.find("/_app/immutable/") else {
        eprintln!("web UI not built into this binary; skipping asset checks");
        return;
    };
    let rest = &index.body[start..];
    let asset = &rest[..rest.find('"').unwrap()];
    let r = env.get(asset);
    assert_eq!(r.status, 200, "{asset}");
    assert!(r.header("content-type").unwrap().contains("javascript") || asset.ends_with(".css"));
    assert!(r.header("cache-control").unwrap().contains("immutable"));
    assert_eq!(env.get("/_app/immutable/nope.js").status, 404);
}

#[test]
fn every_command_has_help() {
    let env = Env::new(&[]);
    for args in [
        &["--help"][..],
        &["serve", "--help"],
        &["validate", "-h"],
        &["user", "--help"],
        &["token", "-h"],
        &["user", "help"],
    ] {
        let (ok, out, err) = env.cli(args, "");
        assert!(ok, "{args:?} failed: {err}");
        assert!(out.contains("USAGE:"), "{args:?}: {out}");
    }
    let (_, out, _) = env.cli(&["token", "help"], "");
    assert!(out.starts_with("USAGE:\n    cue user add"), "{out}");
}

#[test]
fn readyz_checks_storage() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new(&[("hello", HELLO)]);
    let r = env.get("/readyz");
    assert_eq!(r.status, 200, "{}", r.body);
    let v = r.json();
    assert_eq!(v["status"], "ready");
    for check in ["database", "runs_dir", "config"] {
        assert_eq!(v["checks"][check], "ok", "{v}");
    }
    // A runs dir Cue can't write to: runs would fail to start.
    let runs = env.data_dir().join("runs");
    std::fs::set_permissions(&runs, std::fs::Permissions::from_mode(0o555)).unwrap();
    let r = env.get("/readyz");
    std::fs::set_permissions(&runs, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(r.status, 503, "{}", r.body);
    let v = r.json();
    assert_eq!(v["status"], "not_ready");
    assert_ne!(v["checks"]["runs_dir"], "ok", "{v}");
    assert_eq!(v["checks"]["database"], "ok", "{v}");
    assert_eq!(env.get("/readyz").status, 200);
}

#[test]
fn idempotency_key_makes_run_creation_retry_safe() {
    let env = Env::new(&[("hello", HELLO)]);
    let post = |key: &str, who: &str| {
        let body = json!({"script": "hello", "params": {"who": who}}).to_string();
        env.request(
            "POST",
            "/api/v1/runs",
            Some(&body),
            &[("Idempotency-Key", key)],
        )
    };
    let first = post("deploy-123", "a");
    assert_eq!(first.status, 201, "{}", first.body);
    let id = first.json()["id"].as_str().unwrap().to_string();

    // A retry (say, after a timeout) gets the same run back, not a new one.
    let again = post("deploy-123", "a");
    assert_eq!(again.status, 200, "{}", again.body);
    assert_eq!(again.json()["id"], id.as_str());
    assert_eq!(again.header("idempotent-replayed"), Some("true"));
    env.wait_done(&id);
    let runs = env.get("/api/v1/runs?script=hello").json();
    assert_eq!(runs["items"].as_array().unwrap().len(), 1, "{runs}");

    // The same key for a different request is a client bug.
    let other = post("deploy-123", "b");
    assert_eq!(other.status, 422, "{}", other.body);
    assert!(other.body.contains("Idempotency-Key"), "{}", other.body);

    // Other keys, or none, start new runs; silly keys are refused.
    assert_eq!(post("deploy-124", "a").status, 201);
    assert_eq!(post(&"k".repeat(300), "a").status, 400);
    assert_eq!(post("", "a").status, 400);
}

#[test]
fn json_log_format() {
    let env = Env::new(&[]);
    let (ok, _, err) = env.cli(&["serve", "--log-format", "xml"], "");
    assert!(!ok);
    assert!(err.contains("unknown log format"), "{err}");
    // `validate` shares the option parser, so it rejects a bad env value too.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cue"))
        .args(["validate", "--config"])
        .arg(env.config_dir())
        .env("CUE_LOG_FORMAT", "yaml")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("CUE_LOG_FORMAT"));
}

#[test]
fn data_dir_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new(&[("hello", HELLO)]);
    let id = env.start_run("hello", json!({}));
    env.wait_done(&id);
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let data = env.data_dir();
    assert_eq!(mode(&data), 0o700, "data dir");
    assert_eq!(mode(&data.join("cue.db")), 0o600, "database");
    // Even an existing, too-open data dir is tightened at startup.
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (ok, _, err) = env.cli(&["user", "list"], "");
    assert!(ok, "{err}");
    assert_eq!(mode(&data), 0o700, "tightened by the CLI too");
}
