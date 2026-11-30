use super::*;
use std::collections::HashSet;

#[test]
fn run_ids_are_26_char_crockford_and_unique() {
    let mut seen = HashSet::new();
    for _ in 0..1000 {
        let id = RunId::new().to_string();
        assert_eq!(id.len(), 26);
        assert!(
            id.chars()
                .all(|c| "0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(c)),
            "{id}"
        );
        assert!(seen.insert(id));
    }
}

#[test]
fn run_ids_sort_by_time() {
    let a = RunId::from_parts(1_000, 0);
    let b = RunId::from_parts(2_000, 0);
    assert!(a.to_string() < b.to_string());
    assert!(a < b);
}

#[test]
fn run_id_roundtrips_through_string_and_json() {
    let id = RunId::new();
    let parsed: RunId = id.to_string().parse().unwrap();
    assert_eq!(id, parsed);
    let json = serde_json::to_string(&id).unwrap();
    assert_eq!(serde_json::from_str::<RunId>(&json).unwrap(), id);
    assert_eq!(id.timestamp_ms(), parsed.timestamp_ms());
}

#[test]
fn run_id_rejects_garbage() {
    assert!("".parse::<RunId>().is_err());
    assert!("not-a-ulid-at-all-xxxxxxxxx".parse::<RunId>().is_err());
    assert!("../../../etc/passwd".parse::<RunId>().is_err());
    assert!("0123456789ABCDEFGHJKMNPQRSTU".parse::<RunId>().is_err()); // too long
}

#[test]
fn script_id_validation() {
    assert!(ScriptId::new("deploy").is_ok());
    assert!(ScriptId::new("backups.nightly-v2_x").is_ok());
    assert!(ScriptId::new("").is_err());
    assert!(ScriptId::new("Deploy").is_err());
    assert!(ScriptId::new("a/b").is_err());
    assert!(ScriptId::new(".hidden").is_err());
}

#[test]
fn run_ids_are_strictly_monotonic_within_a_process() {
    // Many ids per millisecond: FIFO ordering (the queue) depends on this.
    let ids: Vec<RunId> = (0..10_000).map(|_| RunId::new()).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]));
}
