//! Retrying runs through the API, and filtering history.

mod common;

use common::Env;
use serde_json::json;

const ECHO: &str = r#"
name = "Echo"
command = ["sh", "-c", "echo \"got $1\"; [ \"$1\" != fail ]", "_", "{msg}"]
[[params]]
name = "msg"
type = "text"
required = true
"#;

const SECRETIVE: &str = r#"
name = "Secretive"
command = ["true", "{token}"]
[[params]]
name = "token"
type = "secret"
"#;

const REPORT: &str = r#"
name = "Report"
command = ["sh", "-c", "printf '{{\"summary\": \"s\", \"status\": \"%s\"}}' \"$1\" > \"$RUN_RESULT_JSON\"", "_", "{status}"]
[[params]]
name = "status"
type = "text"
"#;

#[test]
fn retry_starts_the_same_run_again() {
    let env = Env::new(&[("echo", ECHO), ("secretive", SECRETIVE)]);
    let first = env.start_run("echo", json!({"msg": "fail"}));
    assert_eq!(env.wait_done(&first)["state"], "failed");

    let r = env.post(&format!("/api/v1/runs/{first}/retry"), json!({}));
    assert_eq!(r.status, 201, "{}", r.body);
    let retry = r.json();
    let second = retry["id"].as_str().unwrap().to_string();
    assert_ne!(second, first);
    assert_eq!(retry["trigger"], format!("retry_of:{first}"));
    assert_eq!(retry["params"]["msg"], "fail");
    env.wait_done(&second);
    assert!(env.output(&second).contains("got fail"));

    // Secrets aren't stored, so a run that had one can't be repeated as-is.
    let s = env.start_run("secretive", json!({"token": "hunter2"}));
    env.wait_done(&s);
    let r = env.post(&format!("/api/v1/runs/{s}/retry"), json!({}));
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.contains("secret"), "{}", r.body);
    // Without a secret value it can.
    let s2 = env.start_run("secretive", json!({}));
    env.wait_done(&s2);
    assert_eq!(
        env.post(&format!("/api/v1/runs/{s2}/retry"), json!({}))
            .status,
        201
    );

    assert_eq!(
        env.post("/api/v1/runs/01M8QDRQB69FHWM0YWGR6G2YQ3/retry", json!({}))
            .status,
        404
    );
}

#[test]
fn retry_needs_run_permission_and_visibility() {
    let access = r#"
[[grant]]
users = ["alice"]
scripts = ["echo"]
permissions = ["view", "run", "view_runs:own"]
[[grant]]
users = ["bob"]
scripts = ["echo"]
permissions = ["view", "view_runs:all"]
[[grant]]
users = ["carol"]
scripts = ["echo"]
permissions = ["view", "run", "view_runs:own"]
"#;
    let env = Env::with(&[("echo", ECHO)], "[auth]\nmode = \"local\"\n", access);
    for u in ["alice", "bob", "carol"] {
        env.add_user(u, &format!("pw-{u}-1234"));
    }
    let alice = env.login("alice", "pw-alice-1234");
    let bob = env.login("bob", "pw-bob-1234");
    let carol = env.login("carol", "pw-carol-1234");
    let r = env.as_session(
        &alice,
        "POST",
        "/api/v1/runs",
        Some(json!({"script": "echo", "params": {"msg": "hi"}})),
    );
    let id = r.json()["id"].as_str().unwrap().to_string();
    let retry = |s| {
        env.as_session(
            s,
            "POST",
            &format!("/api/v1/runs/{id}/retry"),
            Some(json!({})),
        )
    };
    assert_eq!(retry(&bob).status, 403, "bob can see it but not run");
    assert_eq!(retry(&carol).status, 404, "carol can't see alice's run");
    let r = retry(&alice);
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.json()["user"], "alice");
}

#[test]
fn history_filters() {
    let env = Env::new(&[("echo", ECHO), ("report", REPORT)]);
    let a = env.start_run("echo", json!({"msg": "a"}));
    env.wait_done(&a);
    let token_run = {
        let r = env.post(&format!("/api/v1/runs/{a}/retry"), json!({}));
        r.json()["id"].as_str().unwrap().to_string()
    };
    env.wait_done(&token_run);
    let ok = env.start_run("report", json!({"status": "ok"}));
    let bad = env.start_run("report", json!({"status": "error"}));
    env.wait_done(&ok);
    env.wait_done(&bad);

    let ids = |q: &str| -> Vec<String> {
        let r = env.get(&format!("/api/v1/runs?{q}"));
        assert_eq!(r.status, 200, "{q}: {}", r.body);
        r.json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(ids("trigger=retry_of"), [token_run.as_str()]);
    assert_eq!(ids("trigger=manual").len(), 3);
    assert_eq!(ids("result=error"), [bad.as_str()]);
    assert_eq!(ids("result=ok&script=report"), [ok.as_str()]);

    // Time range on creation time: ms since the epoch or an ISO date/time (UTC).
    let created = |id: &str| env.run(id)["created_at"].as_i64().unwrap();
    assert_eq!(ids(&format!("since={}", created(&ok))).len(), 2);
    assert_eq!(
        ids(&format!("until={}", created(&token_run))),
        [a.as_str()],
        "until is exclusive"
    );
    assert_eq!(ids("since=2000-01-01").len(), 4);
    assert_eq!(ids("until=2000-01-01T00:00:00Z").len(), 0);

    for bad_q in ["since=yesterday", "result=great", "trigger=bogus"] {
        assert_eq!(
            env.get(&format!("/api/v1/runs?{bad_q}")).status,
            422,
            "{bad_q}"
        );
    }
}
