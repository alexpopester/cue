//! End-to-end: phase 6 operations features (retention, metrics, artifacts,
//! schedules, notifications) through the real binary.

mod common;

use common::Env;
use serde_json::json;

const HELLO: &str = "name = \"Hello\"\ncommand = [\"sh\", \"-c\", \"echo hello\"]\n";

#[test]
fn retention_prunes_old_runs_and_reports_storage() {
    let env = Env::with(&[("hello", HELLO)], "[retention]\nkeep_runs = 2\n", "");
    let ids: Vec<String> = (0..4)
        .map(|_| {
            let id = env.start_run("hello", json!({}));
            env.wait_done(&id);
            id
        })
        .collect();
    let before = env.get("/api/v1/admin/storage").json();
    assert_eq!(before["runs"], 4);
    assert!(before["runs_bytes"].as_u64().unwrap() > 0);
    assert!(before["database_bytes"].as_u64().unwrap() > 0);

    let r = env.post("/api/v1/admin/retention", json!({}));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["runs"], 2);

    let listed = env.get("/api/v1/runs").json();
    let kept: Vec<&str> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        kept,
        vec![ids[3].as_str(), ids[2].as_str()],
        "newest two kept"
    );
    assert!(!env.run_dir(&ids[0]).exists() && !env.run_dir(&ids[1]).exists());
    assert!(env.run_dir(&ids[3]).exists());
    assert_eq!(env.get("/api/v1/admin/storage").json()["runs"], 2);
}

#[test]
fn metrics_are_off_by_default() {
    let env = Env::new(&[("hello", HELLO)]);
    assert_eq!(env.get("/metrics").status, 404);
}

#[test]
fn metrics_with_a_token() {
    let token_file =
        std::env::temp_dir().join(format!("cue-metrics-token-{}", cue_core::ids::RunId::new()));
    std::fs::write(&token_file, "scrape-me\n").unwrap();
    let env = Env::with(
        &[("hello", HELLO)],
        &format!(
            "[metrics]\nenabled = true\ntoken_file = \"{}\"\n",
            token_file.display()
        ),
        "",
    );
    let id = env.start_run("hello", json!({}));
    env.wait_done(&id);
    // Counters are updated from run events; give the event loop a moment.
    std::thread::sleep(std::time::Duration::from_millis(500));

    assert_eq!(env.get("/metrics").status, 401);
    let bad = env.request("GET", "/metrics", None, &[("Authorization", "Bearer nope")]);
    assert_eq!(bad.status, 401);
    let r = env.request(
        "GET",
        "/metrics",
        None,
        &[("Authorization", "Bearer scrape-me")],
    );
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.header("content-type")
            .unwrap()
            .starts_with("text/plain; version=0.0.4")
    );
    assert!(
        r.body
            .contains("cue_runs_total{script=\"hello\",state=\"succeeded\"} 1\n"),
        "{}",
        r.body
    );
    assert!(
        r.body
            .contains("cue_run_duration_seconds_count{script=\"hello\"} 1\n"),
        "{}",
        r.body
    );
    assert!(r.body.contains("cue_scripts 1\n"));
}

const REPORT: &str = r#"
name = "Report"
artifacts = ["report.txt", "*.html", "missing.pdf"]
command = ["sh", "-c", '''
mkdir -p "$RUN_ARTIFACTS_DIR/sub"
echo "all good" > "$RUN_ARTIFACTS_DIR/report.txt"
echo "<script>alert(1)</script>" > "$RUN_ARTIFACTS_DIR/page.html"
echo nested > "$RUN_ARTIFACTS_DIR/sub/data.csv"
printf '%s' '{{"summary": "Checked 3 hosts", "status": "warning", "fields": {{"hosts": 3}}, "links": [{{"label": "Docs", "url": "https://example.com"}}]}}' > "$RUN_RESULT_JSON"
''']
"#;

const BAD_RESULT: &str = r#"
name = "Bad result"
command = ["sh", "-c", 'echo "{{not json" > "$RUN_RESULT_JSON"']
"#;

#[test]
fn results_and_artifacts() {
    let env = Env::with(&[("report", REPORT), ("bad", BAD_RESULT)], "", "");
    let id = env.start_run("report", json!({}));
    env.wait_done(&id);
    let run = env.run(&id);
    assert_eq!(run["state"], "succeeded", "{run}");
    assert_eq!(run["result"]["summary"], "Checked 3 hosts");
    assert_eq!(run["result"]["status"], "warning");
    assert_eq!(run["result"]["fields"]["hosts"], 3);
    assert!(run["result_error"].is_null());

    let arts = env.get(&format!("/api/v1/runs/{id}/artifacts")).json();
    let paths: Vec<&str> = arts["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["page.html", "report.txt", "sub/data.csv"]);
    let declared: Vec<(String, bool)> = arts["declared"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["pattern"].as_str().unwrap().to_string(),
                d["found"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        declared,
        vec![
            ("report.txt".into(), true),
            ("*.html".into(), true),
            ("missing.pdf".into(), false)
        ]
    );

    let txt = env.get(&format!("/api/v1/runs/{id}/artifacts/report.txt"));
    assert_eq!(txt.status, 200);
    assert_eq!(txt.body, "all good\n");
    assert_eq!(
        txt.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(txt.header("x-content-type-options"), Some("nosniff"));
    let nested = env.get(&format!("/api/v1/runs/{id}/artifacts/sub/data.csv"));
    assert_eq!(nested.body, "nested\n");
    // HTML can't run with the session's origin.
    let html = env.get(&format!("/api/v1/runs/{id}/artifacts/page.html"));
    assert_eq!(html.header("content-security-policy"), Some("sandbox"));
    // No escaping the artifacts dir.
    for bad in [
        "../output.log",
        "..%2Foutput.log",
        "sub/..%2F..%2Foutput.log",
    ] {
        let r = env.get(&format!("/api/v1/runs/{id}/artifacts/{bad}"));
        assert_eq!(r.status, 404, "{bad}: {}", r.body);
    }

    // Signed links work without a session, for that file only.
    let link = env.post(
        &format!("/api/v1/runs/{id}/links"),
        json!({"path": "report.txt"}),
    );
    assert_eq!(link.status, 201, "{}", link.body);
    let url = link.json()["url"].as_str().unwrap().to_string();
    assert!(url.starts_with("/a/"), "{url}");
    let via_link = env.get(&url);
    assert_eq!(via_link.status, 200);
    assert_eq!(via_link.body, "all good\n");
    assert_eq!(env.get("/a/forged.0000").status, 404);
    let missing = env.post(
        &format!("/api/v1/runs/{id}/links"),
        json!({"path": "nope.txt"}),
    );
    assert_eq!(missing.status, 404);

    // An invalid result file is reported, not fatal.
    let bad = env.start_run("bad", json!({}));
    env.wait_done(&bad);
    let run = env.run(&bad);
    assert_eq!(run["state"], "succeeded");
    assert!(run["result"].is_null());
    assert!(
        run["result_error"].as_str().unwrap().contains("JSON"),
        "{run}"
    );
}

#[test]
fn artifacts_follow_run_visibility() {
    let access = "[[grant]]\nusers = [\"alice\", \"bob\"]\nscripts = [\"*\"]\npermissions = [\"view\", \"run\", \"view_runs:own\"]\n";
    let env = Env::with(&[("report", REPORT)], "[auth]\nmode = \"local\"\n", access);
    env.add_user("alice", "pw-alice-123");
    env.add_user("bob", "pw-bob-1234");
    let alice = env.login("alice", "pw-alice-123");
    let bob = env.login("bob", "pw-bob-1234");
    let r = env.as_session(
        &alice,
        "POST",
        "/api/v1/runs",
        Some(json!({"script": "report"})),
    );
    let id = r.json()["id"].as_str().unwrap().to_string();
    for _ in 0..100 {
        let s = env
            .as_session(&alice, "GET", &format!("/api/v1/runs/{id}"), None)
            .json();
        if s["state"] == "succeeded" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let path = format!("/api/v1/runs/{id}/artifacts/report.txt");
    assert_eq!(env.as_session(&alice, "GET", &path, None).status, 200);
    assert_eq!(env.as_session(&bob, "GET", &path, None).status, 404);
    assert_eq!(env.get(&path).status, 401);
    let link = env.as_session(
        &bob,
        "POST",
        &format!("/api/v1/runs/{id}/links"),
        Some(json!({"path": "report.txt"})),
    );
    assert_eq!(link.status, 404, "bob can't mint links for alice's run");
}

// --- schedules -------------------------------------------------------------

const GREET: &str = r#"
name = "Greet"
tags = ["demo"]
command = ["sh", "-c", 'echo "hello, $1"', "_", "{who}"]
[[params]]
name = "who"
type = "text"
default = "world"
"#;

const SECRETIVE: &str = r#"
name = "Secretive"
tags = ["demo"]
command = ["echo", "{token}"]
[[params]]
name = "token"
type = "secret"
required = true
"#;

/// `at <UTC time n seconds from now>`
fn at_in(secs: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let c = cue_core::tz::secs_to_civil(now + secs);
    format!(
        "at {:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        c.year, c.month, c.day, c.hour, c.minute, c.second
    )
}

fn wait_for<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

#[test]
fn file_defined_schedules_fire() {
    let ticking = format!(
        "{GREET}[[schedules]]\nname = \"tick\"\nwhen = \"every 2s\"\nparams = {{ who = \"cron\" }}\n"
    );
    let env = Env::with(&[("greet", &ticking)], "", "");
    let run = wait_for("a scheduled run", 10, || {
        let runs = env.get("/api/v1/runs").json();
        runs["items"].as_array().unwrap().first().cloned()
    });
    assert_eq!(run["trigger"], "schedule:file:greet:tick");
    assert_eq!(run["user"], "schedule");
    let id = run["id"].as_str().unwrap().to_string();
    env.wait_done(&id);
    assert_eq!(env.output(&id), "hello, cron\n");

    let list = env.get("/api/v1/schedules").json();
    let s = &list["items"][0];
    assert_eq!(s["kind"], "file");
    assert_eq!(s["name"], "tick");
    assert_eq!(s["when"], "every 2s");
    assert_eq!(s["can_edit"], false);
    assert!(s["next_at"].as_i64().unwrap() > 0);
}

const SCHED_ACCESS: &str = r#"
[[grant]]
users = ["alice"]
tags = ["demo"]
permissions = ["view", "run", "schedule", "view_runs:own"]

[[grant]]
users = ["bob"]
tags = ["demo"]
permissions = ["view", "run"]

[admins]
users = ["root"]
"#;

#[test]
fn user_schedules_lifecycle() {
    let env = Env::with(
        &[("greet", GREET), ("secretive", SECRETIVE)],
        "[auth]\nmode = \"local\"\n",
        SCHED_ACCESS,
    );
    for u in ["alice", "bob", "root"] {
        env.add_user(u, &format!("pw-{u}-1234"));
    }
    let alice = env.login("alice", "pw-alice-1234");
    let bob = env.login("bob", "pw-bob-1234");
    let root = env.login("root", "pw-root-1234");
    let create =
        |s, body: serde_json::Value| env.as_session(s, "POST", "/api/v1/schedules", Some(body));

    // Needs the `schedule` permission.
    assert_eq!(
        create(&bob, json!({"script": "greet", "when": "@daily"})).status,
        403
    );
    // Validation.
    let r = create(&alice, json!({"script": "greet", "when": "every 10s"}));
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.contains("1 minute"), "{}", r.body);
    let r = create(&alice, json!({"script": "secretive", "when": "@daily"}));
    assert_eq!(r.status, 422);
    assert!(r.body.contains("secret"), "{}", r.body);
    assert_eq!(
        create(
            &alice,
            json!({"script": "greet", "when": "@daily", "timezone": "Mars/Olympus"})
        )
        .status,
        422
    );
    assert_eq!(
        create(&alice, json!({"script": "greet", "when": "0 25 * * *"})).status,
        422
    );
    assert_eq!(
        create(
            &alice,
            json!({"script": "greet", "when": "at 2000-01-01T00:00"})
        )
        .status,
        422,
        "in the past"
    );
    assert_eq!(
        create(
            &alice,
            json!({"script": "greet", "when": "@daily", "params": {"nope": 1}})
        )
        .status,
        422
    );

    // A one-off a few seconds from now fires as alice.
    let r = create(
        &alice,
        json!({"script": "greet", "name": "soon", "when": at_in(3), "params": {"who": "later"}}),
    );
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.json()["id"].as_i64().unwrap();
    let daily = create(
        &alice,
        json!({"script": "greet", "name": "daily", "when": "30 6 * * *", "timezone": "UTC"}),
    );
    let daily_id = daily.json()["id"].as_i64().unwrap();

    let names = |s| -> Vec<String> {
        env.as_session(s, "GET", "/api/v1/schedules", None).json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(names(&alice), vec!["soon", "daily"]);
    assert!(names(&bob).is_empty(), "not bob's");
    assert_eq!(names(&root), vec!["soon", "daily"], "admins see all");

    let run = wait_for("the one-off run", 15, || {
        let runs = env.as_session(&alice, "GET", "/api/v1/runs", None).json();
        runs["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["trigger"] == format!("schedule:user:{id}"))
            .cloned()
    });
    assert_eq!(run["user"], "alice");
    let run_id = run["id"].as_str().unwrap().to_string();
    wait_for("run to finish", 10, || {
        let r = env
            .as_session(&alice, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .json();
        (r["state"] == "succeeded").then_some(())
    });
    let out = env.as_session(
        &alice,
        "GET",
        &format!("/api/v1/runs/{run_id}/output"),
        None,
    );
    assert_eq!(out.body, "hello, later\n");

    // After firing, the one-off is done.
    let soon = wait_for("one-off to be marked done", 5, || {
        let list = env
            .as_session(&alice, "GET", "/api/v1/schedules", None)
            .json();
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id && s["enabled"] == false)
            .cloned()
    });
    assert!(soon["next_at"].is_null());
    assert_eq!(soon["last_run_id"], run_id.as_str());

    // Pause, then delete. Only the owner or an admin.
    let path = format!("/api/v1/schedules/{daily_id}");
    assert_eq!(
        env.as_session(&bob, "PATCH", &path, Some(json!({"enabled": false})))
            .status,
        404
    );
    let p = env.as_session(&alice, "PATCH", &path, Some(json!({"enabled": false})));
    assert_eq!(p.status, 200, "{}", p.body);
    assert_eq!(p.json()["enabled"], false);
    assert_eq!(env.as_session(&bob, "DELETE", &path, None).status, 404);
    assert_eq!(env.as_session(&root, "DELETE", &path, None).status, 204);
    assert_eq!(names(&alice), vec!["soon"]);
}

#[test]
fn revoked_permission_skips_the_run() {
    let env = Env::with(
        &[("greet", GREET)],
        "[auth]\nmode = \"local\"\n",
        SCHED_ACCESS,
    );
    env.add_user("alice", "pw-alice-1234");
    env.add_user("root", "pw-root-1234");
    let alice = env.login("alice", "pw-alice-1234");
    let root = env.login("root", "pw-root-1234");
    let r = env.as_session(
        &alice,
        "POST",
        "/api/v1/schedules",
        Some(json!({"script": "greet", "when": at_in(6)})),
    );
    assert_eq!(r.status, 201, "{}", r.body);
    // Take alice's grant away before it fires.
    std::fs::write(
        env.config_dir().join("access.toml"),
        "[admins]\nusers = [\"root\"]\n",
    )
    .unwrap();
    let skipped = wait_for("a skipped run", 20, || {
        let runs = env
            .as_session(&root, "GET", "/api/v1/runs?state=skipped", None)
            .json();
        runs["items"].as_array().unwrap().first().cloned()
    });
    assert_eq!(skipped["user"], "alice");
    assert!(
        skipped["error"]
            .as_str()
            .unwrap()
            .contains("no longer has permission"),
        "{skipped}"
    );
}

// --- notifications -----------------------------------------------------------

const FAILS: &str = "name = \"Fails\"\ntags = [\"prod\"]\ncommand = [\"sh\", \"-c\", \"exit 3\"]\n";
const PASSES: &str = "name = \"Passes\"\ntags = [\"prod\"]\ncommand = [\"true\"]\n[[notify]]\non = [\"succeeded\"]\nchannel = \"phone\"\n";

#[test]
fn notifications_are_signed_filtered_and_retried() {
    use common::receiver::Receiver;
    let hook = Receiver::start(vec![500]); // first delivery fails, the retry succeeds
    let phone = Receiver::start(vec![]);
    let secret_file =
        std::env::temp_dir().join(format!("cue-hook-secret-{}", cue_core::ids::RunId::new()));
    std::fs::write(&secret_file, "hook-key\n").unwrap();
    let server = format!(
        "public_url = \"https://cue.example.com\"\n\
         [channels.ops]\ntype = \"webhook\"\nurl = \"{}/hook\"\nsecret_file = \"{}\"\n\
         [channels.phone]\ntype = \"ntfy\"\nurl = \"{}/cue-topic\"\n\
         [[notify]]\non = [\"failed\"]\nchannel = \"ops\"\ntags = [\"prod\"]\n",
        hook.url,
        secret_file.display(),
        phone.url
    );
    let env = Env::with(&[("fails", FAILS), ("passes", PASSES)], &server, "");
    let failed = env.start_run("fails", json!({}));
    env.wait_done(&failed);
    let passed = env.start_run("passes", json!({}));
    env.wait_done(&passed);

    // Webhook: retried once after the 500, then delivered, signed.
    let reqs = wait_for("webhook retry", 15, || {
        let r = hook.taken();
        (r.len() >= 2).then_some(r)
    });
    assert_eq!(reqs.len(), 2, "only the failed run matches the rule");
    let r = &reqs[1];
    assert_eq!(r.path, "/hook");
    assert_eq!(r.headers["x-cue-event"], "failed");
    let expected = format!(
        "sha256={}",
        cue_server::secret::hmac_sha256_hex(b"hook-key", &r.body)
    );
    assert_eq!(
        r.headers["x-cue-signature"], expected,
        "signature covers the exact body"
    );
    let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(body["run"]["id"], failed.as_str());
    assert_eq!(body["run"]["exit_code"], 3);
    assert_eq!(
        body["run"]["url"],
        format!("https://cue.example.com/runs/{failed}")
    );

    // ntfy: the script-level rule for `succeeded`.
    let n = wait_for("ntfy delivery", 10, || phone.taken().into_iter().next());
    assert_eq!(n.path, "/cue-topic");
    assert_eq!(n.headers["title"], "Cue: Passes succeeded");
    assert!(String::from_utf8_lossy(&n.body).contains(&passed));

    // The admin view shows outcomes, including the retry.
    let log = wait_for("delivery log", 10, || {
        let l = env.get("/api/v1/admin/notifications").json();
        let items = l["items"].as_array().unwrap().clone();
        (items.len() >= 2).then_some(items)
    });
    let ops = log.iter().find(|d| d["channel"] == "ops").unwrap();
    assert_eq!(ops["ok"], true);
    assert_eq!(ops["attempts"], 2);
    let _ = std::fs::remove_file(&secret_file);
}

// --- collect -------------------------------------------------------------------

#[test]
fn collect_copies_files_from_allowed_roots() {
    let base =
        std::env::temp_dir().join(format!("cue-collect-e2e-{}", cue_core::ids::RunId::new()));
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(root.join("out")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let script = format!(
        r#"
name = "Collector"
collect = ["{root}/out/{{name}}-*.txt", "{outside}/*.txt"]
command = ["sh", "-c", 'echo one > "$0/out/$2-1.txt"; echo two > "$0/out/$2-2.txt"; echo nope > "$1/leak.txt"', "{root}", "{outside}", "{{name}}"]
[[params]]
name = "name"
type = "text"
"#,
        root = root.display(),
        outside = outside.display()
    );
    let env = Env::with(
        &[("collector", &script)],
        &format!("allowed_collect_roots = [\"{}\"]\n", root.display()),
        "",
    );
    let id = env.start_run("collector", json!({"name": "rep"}));
    env.wait_done(&id);
    assert_eq!(env.run(&id)["state"], "succeeded");
    let arts = env.get(&format!("/api/v1/runs/{id}/artifacts")).json();
    let paths: Vec<&str> = arts["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["_cue_collect.log", "rep-1.txt", "rep-2.txt"]);
    assert_eq!(
        env.get(&format!("/api/v1/runs/{id}/artifacts/rep-2.txt"))
            .body,
        "two\n"
    );
    let log = env
        .get(&format!("/api/v1/runs/{id}/artifacts/_cue_collect.log"))
        .body;
    assert!(log.contains("outside allowed_collect_roots"), "{log}");
    let _ = std::fs::remove_dir_all(&base);
}

// --- personal subscriptions ----------------------------------------------------

#[test]
fn personal_subscriptions_respect_run_visibility() {
    use common::receiver::Receiver;
    let rx = Receiver::start(vec![]);
    let access = r#"
[[grant]]
users = ["alice"]
tags = ["demo"]
permissions = ["view", "run", "view_runs:own"]
[[grant]]
users = ["bob"]
tags = ["demo"]
permissions = ["view", "run", "view_runs:all"]
"#;
    let server = format!(
        "[auth]\nmode = \"local\"\n[subscriptions]\nurl_prefixes = [\"{}/\"]\n",
        rx.url
    );
    let env = Env::with(
        &[("greet", GREET), ("other", OTHER_SCRIPT)],
        &server,
        access,
    );
    env.add_user("alice", "pw-alice-1234");
    env.add_user("bob", "pw-bob-1234");
    let alice = env.login("alice", "pw-alice-1234");
    let bob = env.login("bob", "pw-bob-1234");
    let sub = |s, body: serde_json::Value| {
        env.as_session(s, "POST", "/api/v1/me/subscriptions", Some(body))
    };

    // Validation.
    let r = sub(
        &alice,
        json!({"script": "greet", "events": ["succeeded"], "kind": "ntfy", "url": "http://169.254.169.254/x"}),
    );
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.body.contains("allowed"), "{}", r.body);
    assert_eq!(sub(&alice, json!({"script": "greet", "events": ["exploded"], "kind": "ntfy", "url": format!("{}/a", rx.url)})).status, 422);
    assert_eq!(sub(&alice, json!({"script": "other", "events": ["succeeded"], "kind": "ntfy", "url": format!("{}/a", rx.url)})).status, 404, "can't see it");

    let a = sub(
        &alice,
        json!({"script": "greet", "events": ["succeeded"], "kind": "ntfy", "url": format!("{}/alice", rx.url)}),
    );
    assert_eq!(a.status, 201, "{}", a.body);
    let a_id = a.json()["id"].as_i64().unwrap();
    let b = sub(
        &bob,
        json!({"script": "greet", "events": ["succeeded"], "kind": "webhook", "url": format!("{}/bob", rx.url)}),
    );
    assert_eq!(b.status, 201, "{}", b.body);
    let mine = env
        .as_session(&alice, "GET", "/api/v1/me/subscriptions", None)
        .json();
    assert_eq!(mine["items"].as_array().unwrap().len(), 1);

    let run_as = |s, who: &str| {
        let r = env.as_session(
            s,
            "POST",
            "/api/v1/runs",
            Some(json!({"script": "greet", "params": {"who": who}})),
        );
        assert_eq!(r.status, 201, "{}", r.body);
    };
    // bob's run: bob (view_runs:all) hears about it, alice (own only) doesn't.
    run_as(&bob, "b");
    wait_for("bob's notification", 30, || {
        rx.taken().iter().any(|c| c.path == "/bob").then_some(())
    });
    // alice's run: both hear about it.
    run_as(&alice, "a");
    wait_for("alice's notification", 30, || {
        rx.taken().iter().any(|c| c.path == "/alice").then_some(())
    });
    std::thread::sleep(std::time::Duration::from_millis(500));
    let paths: Vec<String> = rx.taken().into_iter().map(|c| c.path).collect();
    assert_eq!(
        paths.iter().filter(|p| *p == "/alice").count(),
        1,
        "{paths:?}"
    );
    assert_eq!(
        paths.iter().filter(|p| *p == "/bob").count(),
        2,
        "{paths:?}"
    );

    // Deleting stops it; others can't delete yours.
    let path = format!("/api/v1/me/subscriptions/{a_id}");
    assert_eq!(env.as_session(&bob, "DELETE", &path, None).status, 404);
    assert_eq!(env.as_session(&alice, "DELETE", &path, None).status, 204);
    run_as(&alice, "again");
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let alice_count = rx.taken().iter().filter(|c| c.path == "/alice").count();
    assert_eq!(alice_count, 1);
}

const OTHER_SCRIPT: &str = "name = \"Other\"\ntags = [\"internal\"]\ncommand = [\"true\"]\n";

const CHATTY: &str = r#"
name = "Chatty"
command = ["sh", "-c", "i=0; while [ $i -lt 200 ]; do echo 0123456789012345678901234567890123456789; i=$((i+1)); done"]
"#;

#[test]
fn default_output_limit_applies_to_scripts_without_one() {
    let env = Env::with(&[("chatty", CHATTY)], "runner.max_output = \"1kb\"\n", "");
    let id = env.start_run("chatty", json!({}));
    let run = env.wait_done(&id);
    assert_eq!(run["state"], "succeeded", "{run}");
    assert_eq!(run["truncated"], true, "{run}");
}

#[test]
fn low_disk_space_refuses_new_runs() {
    // No disk has this much free, so the server must consider itself full.
    let env = Env::with(
        &[("chatty", CHATTY)],
        "runner.min_free_space = \"1000000gb\"\n",
        "",
    );
    let r = env.post("/api/v1/runs", json!({"script": "chatty"}));
    assert_eq!(r.status, 507, "{}", r.body);
    assert!(r.body.contains("free"), "{}", r.body);
    let ready = env.get("/readyz");
    assert_eq!(ready.status, 503);
    assert_eq!(ready.json()["checks"]["disk"], "failed");
    let storage = env.get("/api/v1/admin/storage").json();
    assert!(storage["free_bytes"].as_u64().unwrap() > 0, "{storage}");
    assert_eq!(storage["low_disk"], true, "{storage}");
}

const BIG_ARTIFACT: &str = r#"
name = "Big artifact"
command = ["sh", "-c", "head -c 5000 /dev/zero > \"$RUN_ARTIFACTS_DIR/big.bin\"; echo done"]
"#;

#[test]
fn artifacts_over_the_limit_fail_the_run() {
    let env = Env::with(
        &[("big", BIG_ARTIFACT)],
        "runner.max_artifacts = \"1kb\"\n",
        "",
    );
    let id = env.start_run("big", json!({}));
    let run = env.wait_done(&id);
    assert_eq!(run["state"], "failed", "{run}");
    assert!(
        run["error"]
            .as_str()
            .unwrap_or("")
            .contains("max_artifacts"),
        "{run}"
    );
    let arts = env.get(&format!("/api/v1/runs/{id}/artifacts")).json();
    assert_eq!(arts["items"].as_array().unwrap().len(), 0, "{arts}");

    // A script's own limit wins over the server default.
    let env = Env::with(
        &[("big", &format!("{BIG_ARTIFACT}max_artifacts = \"10kb\"\n"))],
        "runner.max_artifacts = \"1kb\"\n",
        "",
    );
    let id = env.start_run("big", json!({}));
    assert_eq!(env.wait_done(&id)["state"], "succeeded");
}

fn my_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    let p = std::env::temp_dir().join(format!("cue-uid-{}", cue_core::ids::RunId::new()));
    std::fs::write(&p, "").unwrap();
    let uid = std::fs::metadata(&p).unwrap().uid();
    let _ = std::fs::remove_file(&p);
    uid
}

const WHOAMI: &str = r#"
name = "Who am I"
command = ["sh", "-c", "echo \"uid=$(id -u) home=$HOME\"; echo '{{\"summary\":\"hi\"}}' > \"$RUN_RESULT_JSON\"; echo x > \"$RUN_ARTIFACTS_DIR/a.txt\""]
"#;

#[test]
fn os_user_runs_scripts_as_that_account() {
    // Cue's own uid (no privileges needed): the account's environment applies.
    let uid = my_uid();
    let env = Env::with(
        &[("who", &format!("{WHOAMI}os_user = \"{uid}\"\n"))],
        "",
        "",
    );
    let id = env.start_run("who", json!({}));
    let run = env.wait_done(&id);
    assert_eq!(run["state"], "succeeded", "{run}");
    assert_eq!(run["result"]["summary"], "hi", "{run}");
    assert!(env.output(&id).contains(&format!("uid={uid} ")));
    let arts = env.get(&format!("/api/v1/runs/{id}/artifacts")).json();
    assert_eq!(arts["items"].as_array().unwrap().len(), 1, "{arts}");
}

#[test]
fn unknown_os_user_is_reported() {
    let env = Env::with(
        &[("who", &format!("{WHOAMI}os_user = \"no-such-user-cue\"\n"))],
        "",
        "",
    );
    let r = env.post("/api/v1/runs", json!({"script": "who"}));
    assert_eq!(r.status, 500, "{}", r.body);
    assert!(r.body.contains("no such user"), "{}", r.body);
}

#[test]
fn os_user_without_privileges_fails_the_run_with_a_hint() {
    let uid = my_uid();
    if uid == 0 {
        return; // root can switch users; the Docker test covers that.
    }
    let other = if uid == 65534 { 65533 } else { 65534 };
    let env = Env::with(
        &[("who", WHOAMI)],
        &format!("runner.os_user = \"{other}:{other}\"\n"),
        "",
    );
    let id = env.start_run("who", json!({}));
    let run = env.wait_done(&id);
    assert_eq!(run["state"], "failed", "{run}");
    let err = run["error"].as_str().unwrap_or("");
    assert!(err.contains("os_user") && err.contains("root"), "{err}");
    // The data dir is opened up for traversal only (not listing).
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(env.data_dir().join("runs"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o007, 0o001, "{mode:o}");
}
