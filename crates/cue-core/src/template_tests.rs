use super::*;
use std::collections::BTreeMap;

fn lit(s: &str) -> Part {
    Part::Lit(s.into())
}
fn r(s: &str) -> Part {
    Part::Ref(s.into())
}

#[test]
fn parses_literals_refs_and_escapes() {
    assert_eq!(parse("echo").unwrap(), Element::Parts(vec![lit("echo")]));
    assert_eq!(parse("{env}").unwrap(), Element::Parts(vec![r("env")]));
    assert_eq!(
        parse("--env={env}.{region}").unwrap(),
        Element::Parts(vec![lit("--env="), r("env"), lit("."), r("region")])
    );
    assert_eq!(
        parse("{{literal}}").unwrap(),
        Element::Parts(vec![lit("{literal}")])
    );
    assert_eq!(parse("").unwrap(), Element::Parts(vec![]));
}

#[test]
fn parses_spread_and_conditional() {
    assert_eq!(
        parse("{services...}").unwrap(),
        Element::Spread("services".into())
    );
    assert_eq!(
        parse("{?verbose:--verbose}").unwrap(),
        Element::Conditional {
            flag: "verbose".into(),
            then: vec![lit("--verbose")]
        }
    );
    assert_eq!(
        parse("{?name:--name={name}}").unwrap(),
        Element::Conditional {
            flag: "name".into(),
            then: vec![lit("--name="), r("name")]
        }
    );
}

#[test]
fn rejects_malformed_templates() {
    for bad in [
        "{",
        "}",
        "{env",
        "env}",
        "{}",
        "{1abc}",
        "{a b}",
        "{a-b}",
        "x{a...}",
        "{a...}y",
        "x{?a:b}",
        "{?a}",
        "{?:x}",
        "{?a:{b...}}",
        "{?a:{?b:c}}",
    ] {
        assert!(parse(bad).is_err(), "should reject {bad:?}");
    }
}

#[test]
fn refs_lists_every_name() {
    let els = parse_all(&["./x", "{a}", "{b...}", "{?c:--d={d}}"]).unwrap();
    let names: Vec<_> = refs(&els).into_iter().collect();
    assert_eq!(names, vec!["a", "b", "c", "d"]);
}

fn vals() -> BTreeMap<String, RenderValue> {
    let mut m = BTreeMap::new();
    m.insert("env".into(), RenderValue::Scalar("prod; rm -rf /".into()));
    m.insert(
        "svc".into(),
        RenderValue::List(vec!["api".into(), "web worker".into()]),
    );
    m.insert("none".into(), RenderValue::List(vec![]));
    m.insert("yes".into(), RenderValue::Bool(true));
    m.insert("no".into(), RenderValue::Bool(false));
    m.insert("empty".into(), RenderValue::Scalar(String::new()));
    m
}

#[test]
fn renders_without_splitting_or_shell_interpretation() {
    let els = parse_all(&["deploy", "--env", "{env}", "{svc...}", "{none...}"]).unwrap();
    let argv = render_argv(&els, &vals()).unwrap();
    assert_eq!(
        argv,
        vec!["deploy", "--env", "prod; rm -rf /", "api", "web worker"]
    );
}

#[test]
fn conditionals_follow_truthiness() {
    let els = parse_all(&[
        "{?yes:--yes}",
        "{?no:--no}",
        "{?empty:--empty}",
        "{?env:--env={env}}",
        "{?none:--none}",
        "{?svc:--svc}",
        "{?missing:--missing}",
    ])
    .unwrap();
    let argv = render_argv(&els, &vals()).unwrap();
    assert_eq!(argv, vec!["--yes", "--env=prod; rm -rf /", "--svc"]);
}

#[test]
fn absent_refs_render_empty_but_keep_the_element() {
    let els = parse_all(&["--x", "{missing}"]).unwrap();
    assert_eq!(render_argv(&els, &vals()).unwrap(), vec!["--x", ""]);
}

#[test]
fn list_in_scalar_position_is_an_error() {
    let els = parse_all(&["--svc={svc}"]).unwrap();
    assert!(render_argv(&els, &vals()).is_err());
}

#[test]
fn render_string_for_env_and_keys() {
    let parts = parse_inline("key-{env}-{yes}").unwrap();
    assert_eq!(
        render_string(&parts, &vals()).unwrap(),
        "key-prod; rm -rf /-true"
    );
    assert!(parse_inline("{a...}").is_err());
    assert!(parse_inline("{?a:b}").is_err());
}

/// Randomized: any scalar value (including braces, quotes, spaces, NULs-free
/// unicode) renders as exactly one argv element, byte-for-byte.
#[test]
fn random_values_are_never_split_or_altered() {
    let mut rng = crate::ids::XorShift::new(0xC0FFEE);
    let alphabet: Vec<char> = "ab {}\"'$`;|&*?\\\n\t-=…é🙂".chars().collect();
    let els = parse_all(&["cmd", "{v}", "--k={v}"]).unwrap();
    for _ in 0..2000 {
        let len = (rng.next() % 24) as usize;
        let s: String = (0..len)
            .map(|_| alphabet[(rng.next() as usize) % alphabet.len()])
            .collect();
        let mut m = BTreeMap::new();
        m.insert("v".to_string(), RenderValue::Scalar(s.clone()));
        let argv = render_argv(&els, &m).unwrap();
        assert_eq!(argv, vec!["cmd".to_string(), s.clone(), format!("--k={s}")]);
    }
}
