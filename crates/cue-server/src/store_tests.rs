use super::*;
use cue_core::ids::RunId;
use cue_core::run::RunState;
use cue_core::spec::ExitInfo;

fn row(script: &str, state: RunState) -> RunRow {
    RunRow {
        id: RunId::new(),
        script_id: script.into(),
        script_name: script.to_uppercase(),
        config_hash: "abc".into(),
        state,
        trigger: "manual".into(),
        user: "anonymous".into(),
        concurrency_key: None,
        params: serde_json::json!({"env": "prod"}),
        display_argv: vec!["echo".into(), "hi".into()],
        run_dir: "/tmp/x".into(),
        created_at: cue_core::now_ms(),
        started_at: None,
        ended_at: None,
        exit_code: None,
        signal: None,
        truncated: false,
        error: None,
    }
}

#[test]
fn insert_get_roundtrip() {
    let s = Store::open_memory().unwrap();
    let r = row("deploy", RunState::Queued);
    s.insert_run(&r).unwrap();
    let got = s.get_run(r.id).unwrap().unwrap();
    assert_eq!(got.script_id, "deploy");
    assert_eq!(got.params["env"], "prod");
    assert_eq!(got.display_argv, vec!["echo", "hi"]);
    assert_eq!(got.state, RunState::Queued);
    assert!(s.get_run(RunId::new()).unwrap().is_none());
}

#[test]
fn state_transitions_and_finish() {
    let s = Store::open_memory().unwrap();
    let r = row("deploy", RunState::Queued);
    s.insert_run(&r).unwrap();
    s.mark_running(r.id, 123).unwrap();
    assert_eq!(s.get_run(r.id).unwrap().unwrap().state, RunState::Running);
    let exit = ExitInfo {
        state: RunState::Failed,
        exit_code: Some(2),
        signal: None,
        started_at: 120,
        ended_at: 200,
        truncated: true,
        error: None,
    };
    s.finish_run(r.id, &exit).unwrap();
    let got = s.get_run(r.id).unwrap().unwrap();
    assert_eq!(got.state, RunState::Failed);
    assert_eq!(got.exit_code, Some(2));
    assert_eq!(got.started_at, Some(120));
    assert_eq!(got.ended_at, Some(200));
    assert!(got.truncated);
}

#[test]
fn finishing_twice_keeps_the_first_result() {
    let s = Store::open_memory().unwrap();
    let r = row("x", RunState::Running);
    s.insert_run(&r).unwrap();
    let a = ExitInfo {
        state: RunState::Succeeded,
        exit_code: Some(0),
        signal: None,
        started_at: 1,
        ended_at: 2,
        truncated: false,
        error: None,
    };
    let b = ExitInfo {
        state: RunState::Lost,
        ..a.clone()
    };
    assert!(s.finish_run(r.id, &a).unwrap());
    assert!(!s.finish_run(r.id, &b).unwrap());
    assert_eq!(s.get_run(r.id).unwrap().unwrap().state, RunState::Succeeded);
}

#[test]
fn active_and_queued_queries() {
    let s = Store::open_memory().unwrap();
    let q1 = row("a", RunState::Queued);
    s.insert_run(&q1).unwrap();
    let run = row("a", RunState::Running);
    s.insert_run(&run).unwrap();
    let q2 = row("b", RunState::Queued);
    s.insert_run(&q2).unwrap();
    let done = row("a", RunState::Succeeded);
    s.insert_run(&done).unwrap();
    let queued: Vec<_> = s
        .runs_in_state(RunState::Queued)
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(queued, vec![q1.id, q2.id], "FIFO");
    assert_eq!(s.runs_in_state(RunState::Running).unwrap().len(), 1);
}

#[test]
fn list_filters_and_paginates_newest_first() {
    let s = Store::open_memory().unwrap();
    let mut ids = Vec::new();
    for i in 0..5 {
        let mut r = row(if i % 2 == 0 { "even" } else { "odd" }, RunState::Succeeded);
        r.id = RunId::from_parts(1_000 + i, 0);
        s.insert_run(&r).unwrap();
        ids.push(r.id);
    }
    let page1 = s
        .list_runs(&RunFilter {
            limit: 2,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        page1.items.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![ids[4], ids[3]]
    );
    let page2 = s
        .list_runs(&RunFilter {
            limit: 2,
            cursor: page1.next_cursor.clone(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        page2.items.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![ids[2], ids[1]]
    );
    let page3 = s
        .list_runs(&RunFilter {
            limit: 2,
            cursor: page2.next_cursor.clone(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page3.items.len(), 1);
    assert!(page3.next_cursor.is_none());

    let even = s
        .list_runs(&RunFilter {
            script: Some("even".into()),
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(even.items.len(), 3);
    let by_q = s
        .list_runs(&RunFilter {
            q: Some("ODD".into()),
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_q.items.len(), 2);
    let by_state = s
        .list_runs(&RunFilter {
            state: Some(RunState::Failed),
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert!(by_state.items.is_empty());
}

#[test]
fn reopening_a_file_db_keeps_data_and_migrations_are_idempotent() {
    let dir = std::env::temp_dir().join(format!("cue-store-{}", RunId::new()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cue.db");
    let r = row("x", RunState::Queued);
    {
        let s = Store::open(&path).unwrap();
        s.insert_run(&r).unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert!(s.get_run(r.id).unwrap().is_some());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn list_runs_visibility() {
    let s = Store::open_memory().unwrap();
    let mk = |script: &str, user: &str| {
        let mut r = row(script, RunState::Succeeded);
        r.user = user.into();
        s.insert_run(&r).unwrap();
        r.id
    };
    let a = mk("deploy", "alice");
    let _b = mk("deploy", "bob");
    let c = mk("logs", "bob");
    let _d = mk("secret", "alice");
    let page = s
        .list_runs(&RunFilter {
            visible: Some(Visibility {
                all_scripts: vec!["logs".into()],
                own_scripts: vec!["deploy".into()],
                user: "alice".into(),
            }),
            limit: 50,
            ..Default::default()
        })
        .unwrap();
    let ids: Vec<_> = page.items.iter().map(|r| r.id).collect();
    assert_eq!(ids, vec![c, a]);
    // Nothing visible means nothing returned (not everything).
    let none = s
        .list_runs(&RunFilter {
            visible: Some(Visibility::default()),
            limit: 50,
            ..Default::default()
        })
        .unwrap();
    assert!(none.items.is_empty());
    // Filter by user.
    let bobs = s
        .list_runs(&RunFilter {
            user: Some("bob".into()),
            limit: 50,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(bobs.items.len(), 2);
}
