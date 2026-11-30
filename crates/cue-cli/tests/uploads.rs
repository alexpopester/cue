//! `file` parameters: upload first, then reference the upload in a run.

mod common;

use common::Env;
use serde_json::json;

const UP: &str = r#"
name = "Upload"
tags = ["demo"]
command = ["sh", "-c", "echo \"path=$1\"; cat \"$1\"; echo; echo size=$(wc -c < \"$1\")", "_", "{data}"]
[[params]]
name = "data"
type = "file"
accept = [".txt", ".csv"]
max_size = "1kb"
required = true
[[params]]
name = "note"
type = "text"
"#;

#[test]
fn upload_then_run() {
    let env = Env::new(&[("up", UP)]);
    let upload = |q: &str, body: &str| {
        env.request(
            "POST",
            &format!("/api/v1/scripts/up/uploads?{q}"),
            Some(body),
            &[],
        )
    };

    // Rejections.
    let r = upload("param=data&filename=x.exe", "nope");
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.contains(".txt"), "{}", r.body);
    assert_eq!(
        upload("param=note&filename=a.txt", "x").status,
        422,
        "not a file param"
    );
    assert_eq!(upload("param=nope&filename=a.txt", "x").status, 422);
    let big = "x".repeat(1025);
    let r = upload("param=data&filename=big.txt", &big);
    assert_eq!(r.status, 413, "{}", r.body);
    assert_eq!(
        env.request(
            "POST",
            "/api/v1/scripts/missing/uploads?param=data&filename=a.txt",
            Some("x"),
            &[]
        )
        .status,
        404
    );

    // Upload: the name is reduced to a safe basename.
    let r = upload(
        "param=data&filename=..%2F..%2Fmy%20report.TXT",
        "hello upload",
    );
    assert_eq!(r.status, 201, "{}", r.body);
    let up = r.json();
    assert_eq!(up["name"], "my_report.TXT");
    assert_eq!(up["size"], 12);
    let upload_id = up["id"].as_str().unwrap().to_string();

    // The form preview accepts it.
    let r = env.post(
        "/api/v1/scripts/up/resolve",
        json!({"values": {"data": upload_id}}),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.json()["errors"].as_object().unwrap().is_empty(),
        "{}",
        r.body
    );

    // Required, and unknown ids are refused.
    let r = env.post("/api/v1/runs", json!({"script": "up", "params": {}}));
    assert_eq!(r.status, 422, "{}", r.body);
    let r = env.post(
        "/api/v1/runs",
        json!({"script": "up", "params": {"data": "upl_00000000000000000000000000000000"}}),
    );
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.contains("upload"), "{}", r.body);

    // Run: the script gets the path of its own copy.
    let id = env.start_run("up", json!({"data": upload_id}));
    let run = env.wait_done(&id);
    assert_eq!(run["state"], "succeeded", "{run}");
    let out = env.output(&id);
    let input = env.run_dir(&id).join("inputs").join("my_report.TXT");
    assert!(out.contains(&format!("path={}", input.display())), "{out}");
    assert!(out.contains("hello upload"), "{out}");
    assert!(out.contains("size=12"), "{out}");
    assert_eq!(std::fs::read_to_string(&input).unwrap(), "hello upload");
    // History shows the file name.
    assert_eq!(run["params"]["data"], "my_report.TXT", "{run}");

    // An upload is used once.
    let r = env.post(
        "/api/v1/runs",
        json!({"script": "up", "params": {"data": upload_id}}),
    );
    assert_eq!(r.status, 422, "{}", r.body);
}

#[test]
fn uploads_belong_to_their_uploader() {
    let access = r#"
[[grant]]
users = ["alice", "bob"]
tags = ["demo"]
permissions = ["view", "run", "view_runs:own"]
[[grant]]
users = ["carol"]
tags = ["demo"]
permissions = ["view"]
"#;
    let env = Env::with(&[("up", UP)], "[auth]\nmode = \"local\"\n", access);
    for u in ["alice", "bob", "carol"] {
        env.add_user(u, &format!("pw-{u}-1234"));
    }
    let alice = env.login("alice", "pw-alice-1234");
    let bob = env.login("bob", "pw-bob-1234");
    let carol = env.login("carol", "pw-carol-1234");
    let upload = |s: &common::Session| {
        env.request(
            "POST",
            "/api/v1/scripts/up/uploads?param=data&filename=a.txt",
            Some("secret data"),
            &[("Cookie", &s.cookie), ("X-CSRF-Token", &s.csrf)],
        )
    };

    // Uploading needs `run`, a session's CSRF token, or a login at all.
    assert_eq!(upload(&carol).status, 403);
    let r = env.request(
        "POST",
        "/api/v1/scripts/up/uploads?param=data&filename=a.txt",
        Some("x"),
        &[("Cookie", &alice.cookie)],
    );
    assert_eq!(r.status, 403, "no CSRF token: {}", r.body);
    assert_eq!(
        env.request(
            "POST",
            "/api/v1/scripts/up/uploads?param=data&filename=a.txt",
            Some("x"),
            &[]
        )
        .status,
        401
    );

    let r = upload(&alice);
    assert_eq!(r.status, 201, "{}", r.body);
    let upload_id = r.json()["id"].as_str().unwrap().to_string();

    // Bob can't use Alice's upload.
    let run = |s, id: &str| {
        env.as_session(
            s,
            "POST",
            "/api/v1/runs",
            Some(json!({"script": "up", "params": {"data": id}})),
        )
    };
    assert_eq!(run(&bob, &upload_id).status, 422);
    let r = run(&alice, &upload_id);
    assert_eq!(r.status, 201, "{}", r.body);
}

#[test]
fn file_params_cannot_be_scheduled() {
    let env = Env::new(&[("up", UP)]);
    let r = env.post(
        "/api/v1/schedules",
        json!({"script": "up", "when": "@daily", "params": {}}),
    );
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.contains("file"), "{}", r.body);
}
