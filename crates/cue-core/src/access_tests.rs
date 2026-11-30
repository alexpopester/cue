use super::*;

fn cfg(src: &str) -> AccessConfig {
    AccessConfig::parse(src).unwrap_or_else(|e| panic!("parse failed: {e}"))
}

const SAMPLE: &str = r#"
[groups]
ops = ["alice", "bob"]
dev = ["carol"]

[[grant]]
groups = ["ops"]
tags = ["prod"]
permissions = ["view", "run", "view_runs:all", "stop_runs:own"]

[[grant]]
groups = ["dev"]
scripts = ["deploy"]
permissions = ["view", "run", "view_runs:own"]

[[grant]]
users = ["dave"]
scripts = ["*"]
permissions = ["view"]

[admins]
groups = ["platform"]
users = ["root"]
"#;

fn tags(t: &[&str]) -> Vec<String> {
    t.iter().map(|s| s.to_string()).collect()
}

#[test]
fn permission_strings_round_trip() {
    for s in [
        "view",
        "run",
        "run_interactive",
        "view_runs:own",
        "view_runs:all",
        "stop_runs:own",
        "stop_runs:all",
        "schedule",
    ] {
        let p: Perm = s.parse().unwrap();
        assert_eq!(p.as_str(), s);
    }
    assert!("view_runs".parse::<Perm>().is_err());
    assert!(
        "admin".parse::<Perm>().is_err(),
        "admin is global, not a script permission"
    );
}

#[test]
fn missing_file_is_empty_config() {
    let dir = std::env::temp_dir().join(format!("cue-access-{}", crate::ids::RunId::new()));
    std::fs::create_dir_all(&dir).unwrap();
    let c = AccessConfig::load(&dir).unwrap();
    assert!(c.grants.is_empty());
}

#[test]
fn rejects_bad_config() {
    let unknown_perm = "[[grant]]\ngroups=[\"a\"]\nscripts=[\"x\"]\npermissions=[\"fly\"]";
    assert!(
        AccessConfig::parse(unknown_perm)
            .unwrap_err()
            .contains("fly")
    );
    let no_target = "[[grant]]\ngroups=[\"a\"]\npermissions=[\"view\"]";
    assert!(
        AccessConfig::parse(no_target)
            .unwrap_err()
            .contains("scripts or tags")
    );
    let no_who = "[[grant]]\nscripts=[\"x\"]\npermissions=[\"view\"]";
    assert!(
        AccessConfig::parse(no_who)
            .unwrap_err()
            .contains("groups or users")
    );
    assert!(AccessConfig::parse("[nope]").is_err());
}

#[test]
fn local_groups_merge_with_external() {
    let c = cfg(SAMPLE);
    let p = c.principal("alice", &tags(&["contractors"]));
    assert!(p.groups.contains("ops"));
    assert!(p.groups.contains("contractors"));
    assert!(!p.admin);
    assert!(c.principal("x", &tags(&["platform"])).admin);
    assert!(c.principal("root", &[]).admin);
}

#[test]
fn grants_by_tag_script_user_and_wildcard() {
    let c = cfg(SAMPLE);
    let alice = c.principal("alice", &[]);
    let carol = c.principal("carol", &[]);
    let dave = c.principal("dave", &[]);

    let prod = c.script_perms(&alice, "anything", &tags(&["prod"]));
    assert!(prod.has(Perm::Run) && prod.has(Perm::ViewRunsAll));
    assert!(!prod.has(Perm::StopRunsAll));
    assert!(c.script_perms(&alice, "deploy", &tags(&["dev"])).is_empty());

    let d = c.script_perms(&carol, "deploy", &[]);
    assert!(d.has(Perm::Run) && d.has(Perm::ViewRunsOwn) && !d.has(Perm::ViewRunsAll));
    assert!(c.script_perms(&carol, "other", &[]).is_empty());

    let w = c.script_perms(&dave, "whatever", &[]);
    assert!(w.has(Perm::View) && !w.has(Perm::Run));
}

#[test]
fn deny_by_default_and_admin_gets_everything() {
    let c = cfg(SAMPLE);
    let nobody = c.principal("eve", &[]);
    assert!(
        c.script_perms(&nobody, "deploy", &tags(&["prod"]))
            .is_empty()
    );
    let root = c.principal("root", &[]);
    let all = c.script_perms(&root, "deploy", &[]);
    for p in Perm::ALL {
        assert!(all.has(p), "{p:?}");
    }
}

#[test]
fn all_implies_own() {
    let c = cfg(
        "[[grant]]\nusers=[\"a\"]\nscripts=[\"s\"]\npermissions=[\"view_runs:all\",\"stop_runs:all\"]",
    );
    let p = c.script_perms(&c.principal("a", &[]), "s", &[]);
    assert!(p.has(Perm::ViewRunsOwn) && p.has(Perm::StopRunsOwn));
}

#[test]
fn scope_intersects() {
    let c = cfg(SAMPLE);
    let alice = c.principal("alice", &[]);
    let full = c.script_perms(&alice, "x", &tags(&["prod"]));
    let scope = Scope {
        scripts: vec![],
        tags: tags(&["prod"]),
        permissions: vec![Perm::View, Perm::ViewRunsAll],
    };
    let limited = full.intersect(scope.perms_for("x", &tags(&["prod"])));
    assert!(limited.has(Perm::View) && !limited.has(Perm::Run));
    assert!(scope.perms_for("x", &tags(&["dev"])).is_empty());
    let by_script = Scope {
        scripts: vec!["x".into()],
        tags: vec![],
        permissions: vec![Perm::Run],
    };
    assert!(by_script.perms_for("x", &[]).has(Perm::Run));
    assert!(by_script.perms_for("y", &[]).is_empty());
}

#[test]
fn cidr_matching() {
    let c: Cidr = "10.0.0.0/8".parse().unwrap();
    assert!(c.contains("10.1.2.3".parse().unwrap()));
    assert!(!c.contains("11.0.0.1".parse().unwrap()));
    let one: Cidr = "127.0.0.1".parse().unwrap();
    assert!(one.contains("127.0.0.1".parse().unwrap()));
    assert!(!one.contains("127.0.0.2".parse().unwrap()));
    let v6: Cidr = "fd00::/8".parse().unwrap();
    assert!(v6.contains("fd12::1".parse().unwrap()));
    assert!(!v6.contains("10.0.0.1".parse().unwrap()));
    // IPv4-mapped IPv6 peers match IPv4 ranges.
    assert!(c.contains("::ffff:10.0.0.9".parse().unwrap()));
    let any: Cidr = "0.0.0.0/0".parse().unwrap();
    assert!(any.contains("8.8.8.8".parse().unwrap()));
    assert!("10.0.0.0/33".parse::<Cidr>().is_err());
    assert!("nope".parse::<Cidr>().is_err());
}
