use super::*;
use serde_json::json;
use std::sync::Arc;

struct Tmp(std::path::PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn script(body: &str) -> (Tmp, Arc<cue_core::config::Script>) {
    let dir = std::env::temp_dir().join(format!("cue-res-{}", cue_core::ids::RunId::new()));
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    let body = body.replace("$DIR", &dir.display().to_string());
    std::fs::write(dir.join("scripts/s.toml"), body).unwrap();
    let loaded = cue_core::config::load_scripts(&dir);
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);
    let s = loaded.scripts["s"].clone();
    (Tmp(dir), s)
}

fn inputs(v: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    v.as_object().unwrap().clone()
}

const FORM: &str = r#"
name = "S"
command = ["deploy", "--env", "{env}", "{?dry:--dry-run}", "{svc...}"]
env = { TOKEN = "{token}" }
[[params]]
name = "env"
type = "choice"
options = ["staging", "prod"]
default = "staging"
required = true
[[params]]
name = "svc"
type = "multi_choice"
options = { command = ["sh", "-c", "echo api-$0; echo web-$0", "{env}"] }
[[params]]
name = "dry"
type = "bool"
[[params]]
name = "token"
type = "secret"
required = true
visible_if = { env = "prod" }
[[params]]
name = "count"
type = "int"
min = 1
"#;

#[tokio::test]
async fn applies_defaults_and_resolves_dependent_options() {
    let (_t, s) = script(FORM);
    let r = Resolver::new().resolve(&s, &inputs(json!({}))).await;
    assert_eq!(r.fields["env"].value, Some(Value::Str("staging".into())));
    let opts: Vec<_> = r.fields["svc"]
        .options
        .as_ref()
        .unwrap()
        .iter()
        .map(|o| o.value.clone())
        .collect();
    assert_eq!(opts, vec!["api-staging", "web-staging"]);
    assert!(!r.fields["token"].visible);
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.preview, vec!["deploy", "--env", "staging"]);
}

#[tokio::test]
async fn changing_a_dependency_changes_options_and_visibility() {
    let (_t, s) = script(FORM);
    let r = Resolver::new()
        .resolve(&s, &inputs(json!({"env": "prod"})))
        .await;
    let opts: Vec<_> = r.fields["svc"]
        .options
        .as_ref()
        .unwrap()
        .iter()
        .map(|o| o.value.clone())
        .collect();
    assert_eq!(opts, vec!["api-prod", "web-prod"]);
    assert!(r.fields["token"].visible);
    assert_eq!(r.errors.get("token").map(String::as_str), Some("required"));
}

#[tokio::test]
async fn validates_values_and_options() {
    let (_t, s) = script(FORM);
    let r = Resolver::new()
        .resolve(
            &s,
            &inputs(json!({"env": "qa", "svc": ["api-staging", "nope"], "count": 0})),
        )
        .await;
    assert!(r.errors["env"].contains("not one of"));
    assert!(r.errors["count"].contains("at least 1"));
    // svc depends on env; env is invalid so svc options came from the invalid value -> "nope" still rejected
    assert!(r.errors.contains_key("svc"));
}

#[tokio::test]
async fn hidden_params_are_dropped_from_values() {
    let (_t, s) = script(FORM);
    let r = Resolver::new()
        .resolve(&s, &inputs(json!({"token": "hunter2"})))
        .await;
    assert!(!r.values.contains_key("token"));
    assert!(r.errors.is_empty());
}

#[tokio::test]
async fn preview_masks_secrets_and_render_produces_real_values() {
    let (_t, s) = script(FORM);
    let r = Resolver::new()
        .resolve(
            &s,
            &inputs(json!({"env": "prod", "token": "hunter2", "dry": true, "svc": ["web-prod"]})),
        )
        .await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(
        r.preview,
        vec!["deploy", "--env", "prod", "--dry-run", "web-prod"]
    );
    let launch = render_launch(&s, &r.values).unwrap();
    assert_eq!(launch.env["TOKEN"], "hunter2");
    assert_eq!(launch.mask, vec!["hunter2"]);
    assert!(
        !serde_json::to_string(&launch.display_params)
            .unwrap()
            .contains("hunter2")
    );
}

#[tokio::test]
async fn failing_source_is_a_field_error_not_a_crash() {
    let (_t, s) = script(
        r#"
name = "S"
command = ["true"]
[[params]]
name = "x"
type = "choice"
options = { command = ["sh", "-c", "echo broken >&2; exit 4"] }
[[params]]
name = "y"
type = "text"
"#,
    );
    let r = Resolver::new()
        .resolve(&s, &inputs(json!({"y": "ok"})))
        .await;
    let err = r.fields["x"].error.as_deref().unwrap();
    assert!(err.contains("broken"), "{err}");
    assert_eq!(r.fields["y"].value, Some(Value::Str("ok".into())));
}

#[tokio::test]
async fn slow_sources_time_out() {
    let (_t, s) = script(
        r#"
name = "S"
command = ["true"]
[[params]]
name = "x"
type = "choice"
options = { command = ["sleep", "10"], timeout = "200ms" }
"#,
    );
    let t = std::time::Instant::now();
    let r = Resolver::new().resolve(&s, &inputs(json!({}))).await;
    assert!(
        r.fields["x"]
            .error
            .as_deref()
            .unwrap()
            .contains("timed out")
    );
    assert!(t.elapsed() < std::time::Duration::from_secs(3));
}

#[tokio::test]
async fn json_source_output_with_labels() {
    let (_t, s) = script(
        r#"
name = "S"
command = ["true"]
[[params]]
name = "x"
type = "choice"
options = { command = ["echo", '[{{"value":"a","label":"Alpha"}},"b"]'] }
"#,
    );
    let r = Resolver::new().resolve(&s, &inputs(json!({}))).await;
    let opts = r.fields["x"].options.clone().unwrap();
    assert_eq!(opts[0].label.as_deref(), Some("Alpha"));
    assert_eq!(opts[1].value, "b");
}

#[tokio::test]
async fn files_source_lists_matching_entries() {
    let (t, s) = script(
        r#"
name = "S"
command = ["true"]
[[params]]
name = "backup"
type = "path"
options = { files = { root = "$DIR/backups", glob = "*.tar" } }
"#,
    );
    std::fs::create_dir_all(t.0.join("backups/sub")).unwrap();
    for f in ["b.tar", "a.tar", "notes.txt"] {
        std::fs::write(t.0.join("backups").join(f), "").unwrap();
    }
    let r = Resolver::new().resolve(&s, &inputs(json!({}))).await;
    let opts: Vec<_> = r.fields["backup"]
        .options
        .as_ref()
        .unwrap()
        .iter()
        .map(|o| o.label.clone().unwrap())
        .collect();
    assert_eq!(opts, vec!["a.tar", "b.tar"]);
}

#[tokio::test]
async fn cache_honours_ttl() {
    let (t, s) = script(
        r#"
name = "S"
command = ["true"]
[[params]]
name = "x"
type = "choice"
options = { command = ["sh", "-c", "echo hit >> $DIR/count; echo a"], ttl = "60s" }
"#,
    );
    let res = Resolver::new();
    for _ in 0..3 {
        res.resolve(&s, &inputs(json!({}))).await;
    }
    let hits = std::fs::read_to_string(t.0.join("count")).unwrap();
    assert_eq!(hits.lines().count(), 1);
}
