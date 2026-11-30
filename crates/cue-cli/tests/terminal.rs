//! End-to-end: interactive runs on a PTY, driven over the WebSocket terminal.

mod common;

use common::Env;
use common::wsclient::Ws;
use serde_json::json;

const ASK: &str = r#"
name = "Ask"
interactive = true
tags = ["demo"]
command = ["sh", "-c", 'printf "name? "; read name; echo "hi $name"; read _; stty size; echo hi > /dev/tty']
"#;

const TRAP: &str = r#"
name = "Trap"
interactive = true
command = ["sh", "-c", 'trap "echo got-int; exit 3" INT; echo ready; while :; do sleep 0.1; done']
"#;

const PLAIN: &str = "name = \"Plain\"\ntags = [\"demo\"]\ncommand = [\"sleep\", \"5\"]\n";

#[test]
fn interactive_run_over_websocket() {
    let env = Env::new(&[("ask", ASK)]);
    let id = env.start_run("ask", json!({}));
    let mut ws = Ws::connect(env.port, &format!("/api/v1/runs/{id}/terminal"), &[]).unwrap();
    let mut out = String::new();
    ws.read_until(&mut out, "name? ");
    ws.send_text(&json!({"type": "input", "data": "cue\n"}).to_string());
    ws.read_until(&mut out, "hi cue");
    ws.send_text(&json!({"type": "resize", "cols": 100, "rows": 40}).to_string());
    ws.send_text(&json!({"type": "input", "data": "\n"}).to_string());
    out += &ws.read_to_close();
    assert!(
        out.contains("40 100"),
        "resize reached the terminal: {out:?}"
    );
    assert!(
        out.contains("hi\r\n"),
        "/dev/tty works (controlling terminal): {out:?}"
    );
    let run = env.wait_done(&id);
    assert_eq!(run["state"], "succeeded", "{run}");
    assert!(
        env.output(&id).contains("hi cue"),
        "the log has the session too"
    );
}

#[test]
fn ctrl_c_interrupts_the_script() {
    let env = Env::new(&[("trap", TRAP)]);
    let id = env.start_run("trap", json!({}));
    let mut ws = Ws::connect(env.port, &format!("/api/v1/runs/{id}/terminal"), &[]).unwrap();
    let mut out = String::new();
    ws.read_until(&mut out, "ready");
    ws.send_text(&json!({"type": "input", "data": "\u{3}"}).to_string());
    ws.read_until(&mut out, "got-int");
    let run = env.wait_done(&id);
    assert_eq!(
        run["exit_code"], 3,
        "SIGINT from the terminal's Ctrl-C: {run}"
    );
}

#[test]
fn terminal_access_rules() {
    let access = r#"
[[grant]]
users = ["alice"]
tags = ["demo"]
permissions = ["view", "run", "run_interactive", "view_runs:all"]
[[grant]]
users = ["bob"]
tags = ["demo"]
permissions = ["view", "run", "view_runs:all"]
"#;
    let env = Env::with(
        &[("ask", ASK), ("plain", PLAIN)],
        "[auth]\nmode = \"local\"\n",
        access,
    );
    env.add_user("alice", "pw-alice-1234");
    env.add_user("bob", "pw-bob-1234");
    let alice = env.login("alice", "pw-alice-1234");
    let bob = env.login("bob", "pw-bob-1234");
    let start = |s: &common::Session, script: &str| {
        env.as_session(s, "POST", "/api/v1/runs", Some(json!({"script": script})))
            .json()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let id = start(&alice, "ask");
    let path = format!("/api/v1/runs/{id}/terminal");
    let cookie = |s: &common::Session| ("Cookie", s.cookie.clone());

    // No session: refused.
    assert!(
        Ws::connect(env.port, &path, &[])
            .unwrap_err()
            .contains("401")
    );
    // A page on another site can't open it with your cookie.
    let (k, v) = cookie(&alice);
    let e = Ws::connect(
        env.port,
        &path,
        &[(k, &v), ("Origin", "https://evil.example")],
    )
    .unwrap_err();
    assert!(e.contains("403"), "{e}");
    // bob can see the run but has no run_interactive.
    let (k, v) = cookie(&bob);
    assert!(
        Ws::connect(env.port, &path, &[(k, &v)])
            .unwrap_err()
            .contains("403")
    );
    // A non-interactive run has no terminal.
    let plain = start(&alice, "plain");
    let (k, v) = cookie(&alice);
    let e = Ws::connect(
        env.port,
        &format!("/api/v1/runs/{plain}/terminal"),
        &[(k, &v)],
    )
    .unwrap_err();
    assert!(e.contains("409"), "{e}");
    // The owner, same origin: allowed.
    let origin = format!("http://127.0.0.1:{}", env.port);
    let mut ws = Ws::connect(env.port, &path, &[(k, &v), ("Origin", &origin)]).unwrap();
    let mut out = String::new();
    ws.read_until(&mut out, "name? ");
    // Clean up the runs.
    for r in [&id, &plain] {
        env.as_session(&alice, "POST", &format!("/api/v1/runs/{r}/kill"), None);
    }
}

#[test]
fn end_event_is_the_full_run_view() {
    // The run page replaces its run with the `end` event: if that lacked
    // `interactive`, the terminal would vanish the moment the run ended.
    let env = Env::new(&[("ask", ASK)]);
    let id = env.start_run("ask", json!({}));
    let mut ws = Ws::connect(env.port, &format!("/api/v1/runs/{id}/terminal"), &[]).unwrap();
    let mut out = String::new();
    ws.read_until(&mut out, "name? ");
    ws.send_text(&json!({"type": "input", "data": "x\n"}).to_string());
    ws.read_until(&mut out, "hi x");
    ws.send_text(&json!({"type": "input", "data": "\n"}).to_string());
    let _ = ws.read_to_close();
    env.wait_done(&id);
    let body = env
        .request(
            "GET",
            &format!("/api/v1/runs/{id}/output"),
            None,
            &[("Accept", "text/event-stream")],
        )
        .body;
    let events = common::sse_events(&body);
    let (_, _, end) = events
        .iter()
        .find(|(e, _, _)| e == "end")
        .expect("end event");
    let end: serde_json::Value = serde_json::from_str(end).unwrap();
    let run = env.run(&id);
    for key in ["interactive", "can_stop", "state", "result"] {
        assert_eq!(end[key], run[key], "{key}: end={end} run={run}");
    }
    assert_eq!(end["interactive"], true);
}
