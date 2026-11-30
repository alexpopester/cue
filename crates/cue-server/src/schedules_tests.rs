use super::*;
use cue_core::config::OnMissed;

#[test]
fn decisions() {
    let grace = GRACE_MS;
    assert_eq!(decide(10_000, 9_999, OnMissed::Skip), Decision::Wait);
    assert_eq!(decide(10_000, 10_000, OnMissed::Skip), Decision::Fire);
    assert_eq!(
        decide(10_000, 10_000 + grace, OnMissed::Skip),
        Decision::Fire,
        "within grace"
    );
    assert_eq!(
        decide(10_000, 10_001 + grace, OnMissed::Skip),
        Decision::Missed
    );
    assert_eq!(
        decide(10_000, 10_001 + grace, OnMissed::RunOnce),
        Decision::Fire,
        "catch up once"
    );
}

#[test]
fn schedule_rows_and_state() {
    let s = crate::store::Store::open_memory().unwrap();
    let uid = s
        .create_user("alice", crate::store::UserKind::Local, None, None)
        .unwrap();
    let row = ScheduleRow {
        id: 0,
        owner_id: Some(uid),
        owner: None,
        script_id: "deploy".into(),
        name: "nightly deploy".into(),
        when_spec: "0 2 * * *".into(),
        timezone: "UTC".into(),
        params: serde_json::json!({"env": "staging"}),
        on_missed: OnMissed::RunOnce,
        enabled: true,
        created_at: 1,
    };
    let id = s.create_schedule(&row).unwrap();
    let got = s.schedule(id).unwrap().unwrap();
    assert_eq!(got.owner.as_deref(), Some("alice"));
    assert_eq!(got.params["env"], "staging");
    assert_eq!(got.on_missed, OnMissed::RunOnce);
    assert_eq!(s.schedules(Some(uid)).unwrap().len(), 1);
    assert_eq!(s.schedules(Some(uid + 1)).unwrap().len(), 0);
    assert_eq!(s.schedules(None).unwrap().len(), 1);
    assert!(s.set_schedule_enabled(id, false).unwrap());
    assert!(!s.schedule(id).unwrap().unwrap().enabled);

    let key = format!("user:{id}");
    assert!(s.schedule_state(&key).unwrap().is_none());
    s.put_schedule_state(&StateRow {
        key: key.clone(),
        spec: "0 2 * * *|UTC".into(),
        next_at: Some(500),
        last_fired_at: Some(400),
        last_run_id: Some("01ABC".into()),
        last_error: None,
    })
    .unwrap();
    let st = s.schedule_state(&key).unwrap().unwrap();
    assert_eq!((st.next_at, st.last_fired_at), (Some(500), Some(400)));
    s.put_schedule_state(&StateRow {
        next_at: None,
        ..st
    })
    .unwrap();
    assert_eq!(
        s.schedule_state(&key).unwrap().unwrap().next_at,
        None,
        "upsert"
    );

    assert!(s.delete_schedule(id).unwrap());
    assert!(
        s.schedule_state(&key).unwrap().is_none(),
        "state goes with the schedule"
    );
    assert!(!s.delete_schedule(id).unwrap());
}
