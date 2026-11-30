use super::*;
use serde_json::json;

fn parse(v: serde_json::Value) -> Result<serde_json::Value, String> {
    parse_result(v.to_string().as_bytes())
}

#[test]
fn accepts_the_documented_shape() {
    let r = parse(json!({
        "summary": "Deployed 3 services to prod",
        "status": "warning",
        "fields": { "version": "1.4.2", "hosts": 3, "canary": true },
        "links": [{ "label": "Grafana", "url": "https://grafana.example.com/d/1" }]
    }))
    .unwrap();
    assert_eq!(r["status"], "warning");
    assert_eq!(r["fields"]["hosts"], 3);
    // Everything is optional.
    assert_eq!(parse(json!({})).unwrap(), json!({}));
    assert_eq!(parse(json!({"summary": "ok"})).unwrap()["summary"], "ok");
}

#[test]
fn rejects_bad_shapes_with_clear_errors() {
    let bad = |v: serde_json::Value, needle: &str| {
        let e = parse(v).unwrap_err();
        assert!(e.contains(needle), "{e:?} should mention {needle:?}");
    };
    bad(json!([1]), "object");
    bad(json!({"status": "great"}), "status");
    bad(json!({"summary": 5}), "summary");
    bad(json!({"summary": "x".repeat(1001)}), "summary");
    bad(json!({"fields": {"nested": {"a": 1}}}), "nested");
    bad(json!({"fields": "x"}), "fields");
    bad(
        json!({"links": [{"label": "x", "url": "javascript:alert(1)"}]}),
        "url",
    );
    bad(json!({"links": [{"label": "x"}]}), "url");
    bad(json!({"links": "x"}), "links");
    bad(json!({"extra": 1}), "extra");
    let many: serde_json::Map<String, serde_json::Value> =
        (0..101).map(|i| (format!("k{i}"), json!(i))).collect();
    bad(json!({"fields": many}), "fields");
    assert!(parse_result(b"not json").unwrap_err().contains("JSON"));
    let huge = format!("{{\"summary\": \"{}\"}}", "x".repeat(MAX_RESULT_BYTES));
    assert!(parse_result(huge.as_bytes()).unwrap_err().contains("64 KB"));
}
