use super::*;
use cue_core::config::{ChannelKind, NotifyRule, ScriptNotify};
use serde_json::json;

fn rule(on: &[&str], channel: &str, tags: &[&str], scripts: &[&str]) -> NotifyRule {
    NotifyRule {
        on: on.iter().map(|s| s.to_string()).collect(),
        channel: channel.into(),
        tags: tags.iter().map(|s| s.to_string()).collect(),
        scripts: scripts.iter().map(|s| s.to_string()).collect(),
    }
}

#[test]
fn rule_matching() {
    let rules = vec![
        rule(&["failed", "timed_out"], "ops", &["prod"], &[]),
        rule(&["succeeded"], "audit", &[], &["deploy"]),
        rule(&["failed"], "everyone", &[], &[]),
    ];
    let script_rules = vec![ScriptNotify {
        on: vec!["failed".into()],
        channel: "ops".into(),
    }];
    let prod = vec!["prod".to_string()];
    assert_eq!(
        targets(&rules, &[], "deploy", &prod, "failed"),
        vec!["ops", "everyone"]
    );
    assert_eq!(
        targets(&rules, &[], "deploy", &[], "failed"),
        vec!["everyone"]
    );
    assert_eq!(
        targets(&rules, &[], "deploy", &[], "succeeded"),
        vec!["audit"]
    );
    assert_eq!(
        targets(&rules, &[], "other", &[], "succeeded"),
        Vec::<String>::new()
    );
    // Script rules add to server rules, without duplicates.
    assert_eq!(
        targets(&rules, &script_rules, "x", &prod, "failed"),
        vec!["ops", "everyone"]
    );
    assert_eq!(targets(&[], &script_rules, "x", &[], "failed"), vec!["ops"]);
    assert!(targets(&[], &script_rules, "x", &[], "stopped").is_empty());
}

fn payload() -> serde_json::Value {
    json!({
        "event": "failed",
        "run": {"id": "01ABC", "script_id": "deploy", "script_name": "Deploy", "state": "failed",
                "exit_code": 2, "user": "alice", "url": "https://cue.example.com/runs/01ABC"},
        "result": {"summary": "2 of 3 hosts failed"}
    })
}

#[test]
fn webhook_messages_are_signed() {
    let m = message(ChannelKind::Webhook, Some("k3y"), &payload(), "d1");
    let h = |k: &str| {
        m.headers
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(h("content-type").as_deref(), Some("application/json"));
    assert_eq!(h("x-cue-event").as_deref(), Some("failed"));
    assert_eq!(h("x-cue-delivery").as_deref(), Some("d1"));
    let expected = format!("sha256={}", crate::secret::hmac_sha256_hex(b"k3y", &m.body));
    assert_eq!(h("x-cue-signature"), Some(expected));
    let body: serde_json::Value = serde_json::from_slice(&m.body).unwrap();
    assert_eq!(body["run"]["id"], "01ABC");
    // No secret, no signature.
    let unsigned = message(ChannelKind::Webhook, None, &payload(), "d1");
    assert!(
        !unsigned
            .headers
            .iter()
            .any(|(n, _)| *n == "x-cue-signature")
    );
}

#[test]
fn ntfy_and_apprise_messages() {
    let n = message(ChannelKind::Ntfy, Some("tok"), &payload(), "d1");
    let h = |k: &str| {
        n.headers
            .iter()
            .find(|(name, _)| *name == k)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(h("title").as_deref(), Some("Cue: Deploy failed"));
    assert_eq!(h("priority").as_deref(), Some("high"));
    assert_eq!(
        h("click").as_deref(),
        Some("https://cue.example.com/runs/01ABC")
    );
    assert_eq!(h("authorization").as_deref(), Some("Bearer tok"));
    let text = String::from_utf8(n.body).unwrap();
    assert!(
        text.contains("exit code 2") && text.contains("2 of 3 hosts failed"),
        "{text}"
    );

    let a = message(ChannelKind::Apprise, None, &payload(), "d1");
    let body: serde_json::Value = serde_json::from_slice(&a.body).unwrap();
    assert_eq!(body["title"], "Cue: Deploy failed");
    assert_eq!(body["type"], "failure");
    assert!(body["body"].as_str().unwrap().contains("alice"));
}

#[test]
fn header_values_are_sanitized() {
    let mut p = payload();
    p["run"]["script_name"] = json!("Evil\r\nX-Injected: yes");
    let n = message(ChannelKind::Ntfy, None, &p, "d1");
    let title = &n.headers.iter().find(|(k, _)| *k == "title").unwrap().1;
    assert!(!title.contains('\n') && !title.contains('\r'), "{title:?}");
}
