use super::*;
use crate::config::{ParamKind, Validator};
use serde_json::json;

fn text() -> ParamKind {
    ParamKind::Text {
        multiline: false,
        pattern: None,
        min_len: None,
        max_len: None,
        validate: None,
    }
}

#[test]
fn coerces_by_type() {
    assert_eq!(
        coerce(&text(), &json!("hi")).unwrap(),
        Value::Str("hi".into())
    );
    assert_eq!(
        coerce(
            &ParamKind::Int {
                min: None,
                max: None
            },
            &json!(5)
        )
        .unwrap(),
        Value::Int(5)
    );
    assert_eq!(
        coerce(
            &ParamKind::Int {
                min: None,
                max: None
            },
            &json!("5")
        )
        .unwrap(),
        Value::Int(5)
    );
    assert!(
        coerce(
            &ParamKind::Int {
                min: None,
                max: None
            },
            &json!(5.5)
        )
        .is_err()
    );
    assert_eq!(
        coerce(
            &ParamKind::Float {
                min: None,
                max: None
            },
            &json!(1.5)
        )
        .unwrap(),
        Value::Float(1.5)
    );
    assert_eq!(
        coerce(&ParamKind::Bool, &json!(true)).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        coerce(&ParamKind::Bool, &json!("false")).unwrap(),
        Value::Bool(false)
    );
    assert!(coerce(&ParamKind::Bool, &json!("yes")).is_err());
    let mc = ParamKind::MultiChoice {
        options: Default::default(),
        min: None,
        max: None,
    };
    assert_eq!(
        coerce(&mc, &json!(["a", "b"])).unwrap(),
        Value::List(vec!["a".into(), "b".into()])
    );
    assert!(coerce(&mc, &json!("a")).is_err());
    assert!(coerce(&text(), &json!(["a"])).is_err());
}

#[test]
fn empty_is_none() {
    assert!(coerce_opt(&text(), &json!("")).unwrap().is_none());
    assert!(coerce_opt(&text(), &json!(null)).unwrap().is_none());
    let mc = ParamKind::MultiChoice {
        options: Default::default(),
        min: None,
        max: None,
    };
    assert!(coerce_opt(&mc, &json!([])).unwrap().is_none());
    assert!(
        coerce_opt(&ParamKind::Bool, &json!(false))
            .unwrap()
            .is_some()
    );
}

#[test]
fn text_constraints() {
    let k = ParamKind::Text {
        multiline: false,
        pattern: Some("^[a-z]+$".into()),
        min_len: Some(2),
        max_len: Some(4),
        validate: None,
    };
    let re = regex::Regex::new("^[a-z]+$").unwrap();
    assert!(check(&k, Some(&re), &Value::Str("abc".into())).is_ok());
    assert!(
        check(&k, Some(&re), &Value::Str("a".into()))
            .unwrap_err()
            .contains("at least")
    );
    assert!(
        check(&k, Some(&re), &Value::Str("abcde".into()))
            .unwrap_err()
            .contains("at most")
    );
    assert!(
        check(&k, Some(&re), &Value::Str("AB".into()))
            .unwrap_err()
            .contains("pattern")
    );
    let single = text();
    assert!(
        check(&single, None, &Value::Str("a\nb".into()))
            .unwrap_err()
            .contains("single line")
    );
}

#[test]
fn validators() {
    let v = |val: Validator, s: &str| {
        let k = ParamKind::Text {
            multiline: false,
            pattern: None,
            min_len: None,
            max_len: None,
            validate: Some(val),
        };
        check(&k, None, &Value::Str(s.into())).is_ok()
    };
    assert!(v(Validator::Ipv4, "10.0.0.1"));
    assert!(!v(Validator::Ipv4, "10.0.0.256"));
    assert!(v(Validator::Ipv6, "::1"));
    assert!(v(Validator::Cidr, "10.0.0.0/8"));
    assert!(v(Validator::Cidr, "fd00::/64"));
    assert!(!v(Validator::Cidr, "10.0.0.0/33"));
    assert!(v(Validator::Email, "a@b.co"));
    assert!(!v(Validator::Email, "nope"));
    assert!(v(Validator::Url, "https://x.io/a?b"));
    assert!(!v(Validator::Url, "javascript:alert(1)"));
    assert!(v(Validator::Hostname, "db-1.internal"));
    assert!(!v(Validator::Hostname, "-bad-.x"));
}

#[test]
fn numeric_and_date_constraints() {
    let k = ParamKind::Int {
        min: Some(1),
        max: Some(10),
    };
    assert!(check(&k, None, &Value::Int(10)).is_ok());
    assert!(check(&k, None, &Value::Int(11)).is_err());
    assert!(check(&ParamKind::Date, None, &Value::Str("2026-02-28".into())).is_ok());
    assert!(check(&ParamKind::Date, None, &Value::Str("2026-02-30".into())).is_err());
    assert!(check(&ParamKind::Date, None, &Value::Str("28/02/2026".into())).is_err());
    assert!(
        check(
            &ParamKind::Datetime,
            None,
            &Value::Str("2026-02-28T13:45".into())
        )
        .is_ok()
    );
    assert!(
        check(
            &ParamKind::Datetime,
            None,
            &Value::Str("2026-02-28T25:00".into())
        )
        .is_err()
    );
}

#[test]
fn choices_must_be_in_options_unless_custom() {
    let opts = vec![Opt::new("a"), Opt::new("b")];
    assert!(check_options(&Value::Str("a".into()), &opts, false).is_ok());
    assert!(check_options(&Value::Str("z".into()), &opts, false).is_err());
    assert!(check_options(&Value::Str("z".into()), &opts, true).is_ok());
    assert!(check_options(&Value::List(vec!["a".into(), "z".into()]), &opts, false).is_err());
}

#[test]
fn visible_if_matching() {
    let mut vals = std::collections::BTreeMap::new();
    vals.insert("env".to_string(), Value::Str("prod".into()));
    vals.insert("n".to_string(), Value::Int(3));
    let cond =
        |s: &str| -> std::collections::BTreeMap<String, toml::Value> { toml::from_str(s).unwrap() };
    assert!(visible(Some(&cond("env = \"prod\"")), &vals));
    assert!(!visible(Some(&cond("env = \"staging\"")), &vals));
    assert!(visible(Some(&cond("env = [\"staging\", \"prod\"]")), &vals));
    assert!(visible(Some(&cond("n = 3")), &vals));
    assert!(!visible(Some(&cond("missing = true")), &vals));
    assert!(visible(None, &vals));
}

#[test]
fn render_values() {
    use crate::template::RenderValue;
    assert_eq!(Value::Int(3).render(), RenderValue::Scalar("3".into()));
    assert_eq!(Value::Bool(true).render(), RenderValue::Bool(true));
    assert_eq!(
        Value::List(vec!["a".into()]).render(),
        RenderValue::List(vec!["a".into()])
    );
}
