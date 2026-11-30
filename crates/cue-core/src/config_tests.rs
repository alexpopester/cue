use super::*;
use std::fs;
use std::path::PathBuf;

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("cue-test-{}", crate::ids::RunId::new()));
        fs::create_dir_all(p.join("scripts")).unwrap();
        Self(p)
    }
    fn script(&self, rel: &str, body: &str) -> &Self {
        let p = self.0.join("scripts").join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
        self
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn errors_for(body: &str) -> Vec<String> {
    let d = TempDir::new();
    d.script("s.toml", body);
    load_scripts(&d.0)
        .errors
        .into_iter()
        .map(|e| e.message)
        .collect()
}

fn assert_error(body: &str, needle: &str) {
    let errs = errors_for(body);
    assert!(
        errs.iter().any(|e| e.contains(needle)),
        "expected error containing {needle:?}, got {errs:#?}"
    );
}

const DEPLOY: &str = r#"
name = "Deploy"
tags = ["prod"]
command = ["./deploy.sh", "--env", "{env}", "{?dry_run:--dry-run}", "{services...}"]
env = { TOKEN = "{token}" }
timeout = "30m"
max_output = "10MB"
concurrency_key = "{env}"

[[params]]
name = "env"
type = "choice"
options = ["staging", "prod"]
default = "staging"
required = true

[[params]]
name = "services"
type = "multi_choice"
options = { command = ["./list.sh", "{env}"], ttl = "60s" }

[[params]]
name = "dry_run"
type = "bool"
default = true

[[params]]
name = "token"
type = "secret"
visible_if = { env = "prod" }
"#;

#[test]
fn loads_a_valid_script_with_derived_id() {
    let d = TempDir::new();
    d.script("ops/deploy.toml", DEPLOY);
    let loaded = load_scripts(&d.0);
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);
    let s = &loaded.scripts["ops.deploy"];
    assert_eq!(s.name, "Deploy");
    assert_eq!(s.timeout, Some(std::time::Duration::from_secs(1800)));
    assert_eq!(s.max_output, Some(10 * 1024 * 1024));
    assert_eq!(s.params.len(), 4);
    assert_eq!(s.hash.len(), 16);
}

#[test]
fn dependency_order_puts_dependencies_first() {
    let d = TempDir::new();
    d.script("deploy.toml", DEPLOY);
    let loaded = load_scripts(&d.0);
    let s = &loaded.scripts["deploy"];
    let order: Vec<&str> = s.order.iter().map(|&i| s.params[i].name.as_str()).collect();
    let pos = |n| order.iter().position(|x| *x == n).unwrap();
    assert!(pos("env") < pos("services"));
    assert!(pos("env") < pos("token"));
    assert_eq!(
        s.param("services").unwrap().deps.iter().collect::<Vec<_>>(),
        vec!["env"]
    );
}

#[test]
fn explicit_id_wins_and_duplicates_are_rejected() {
    let d = TempDir::new();
    d.script(
        "a.toml",
        "id = \"same\"\nname = \"A\"\ncommand = [\"true\"]",
    );
    d.script(
        "b.toml",
        "id = \"same\"\nname = \"B\"\ncommand = [\"true\"]",
    );
    let loaded = load_scripts(&d.0);
    assert_eq!(loaded.scripts.len(), 1);
    assert!(
        loaded
            .errors
            .iter()
            .any(|e| e.message.contains("duplicate script id"))
    );
}

#[test]
fn a_bad_file_does_not_hide_good_ones() {
    let d = TempDir::new();
    d.script("good.toml", "name = \"G\"\ncommand = [\"true\"]");
    d.script("bad.toml", "name = ");
    let loaded = load_scripts(&d.0);
    assert!(loaded.scripts.contains_key("good"));
    assert_eq!(loaded.errors.len(), 1);
    assert!(loaded.errors[0].file.ends_with("bad.toml"));
}

#[test]
fn rejects_unknown_fields() {
    assert_error("name = \"x\"\ncommand = [\"true\"]\nbogus = 1", "bogus");
}

#[test]
fn rejects_empty_command() {
    assert_error("name = \"x\"\ncommand = []", "command must not be empty");
}

#[test]
fn rejects_unknown_template_refs() {
    assert_error(
        "name = \"x\"\ncommand = [\"echo\", \"{nope}\"]",
        "unknown parameter \"nope\"",
    );
    assert_error(
        "name = \"x\"\ncommand = [\"true\"]\nenv = { A = \"{nope}\" }",
        "unknown parameter \"nope\"",
    );
}

#[test]
fn spread_requires_a_list_param() {
    assert_error(
        "name = \"x\"\ncommand = [\"echo\", \"{a...}\"]\n[[params]]\nname = \"a\"\ntype = \"text\"",
        "is not a list",
    );
}

#[test]
fn list_params_cannot_be_used_inline() {
    assert_error(
        "name = \"x\"\ncommand = [\"echo\", \"--a={a}\"]\n[[params]]\nname = \"a\"\ntype = \"multi_choice\"\noptions = [\"1\"]",
        "is a list",
    );
}

#[test]
fn detects_dependency_cycles() {
    assert_error(
        r#"name = "x"
command = ["true"]
[[params]]
name = "a"
type = "choice"
options = { command = ["echo", "{b}"] }
[[params]]
name = "b"
type = "choice"
options = { command = ["echo", "{a}"] }
"#,
        "cycle",
    );
}

#[test]
fn command_sources_cannot_see_secrets_by_default() {
    let body = r#"name = "x"
command = ["true"]
[[params]]
name = "pw"
type = "secret"
[[params]]
name = "dbs"
type = "choice"
options = { command = ["list-dbs", "{pw}"] }
"#;
    assert_error(body, "secret");
    let allowed = format!("allow_secret_inputs = true\n{body}");
    assert!(errors_for(&allowed).is_empty());
}

#[test]
fn secrets_cannot_be_concurrency_keys() {
    assert_error(
        "name = \"x\"\ncommand = [\"true\"]\nconcurrency_key = \"{pw}\"\n[[params]]\nname = \"pw\"\ntype = \"secret\"",
        "secret",
    );
}

#[test]
fn validates_param_definitions() {
    assert_error(
        "name = \"x\"\ncommand = [\"true\"]\n[[params]]\nname = \"a b\"\ntype = \"text\"",
        "invalid parameter name",
    );
    assert_error(
        "name = \"x\"\ncommand = [\"true\"]\n[[params]]\nname = \"a\"\ntype = \"text\"\n[[params]]\nname = \"a\"\ntype = \"bool\"",
        "duplicate parameter",
    );
    assert_error(
        "name = \"x\"\ncommand = [\"true\"]\n[[params]]\nname = \"a\"\ntype = \"text\"\npattern = \"(\"",
        "pattern",
    );
    assert_error(
        "name = \"x\"\ncommand = [\"true\"]\n[[params]]\nname = \"a\"\ntype = \"text\"\nvalidate = \"ipv5\"",
        "unknown variant `ipv5`",
    );
    assert_error(
        "name = \"x\"\ncommand = [\"true\"]\n[[params]]\nname = \"a\"\ntype = \"int\"\nmin = 5\nmax = 1",
        "min",
    );
    assert_error(
        "name = \"x\"\ncommand = [\"true\"]\n[[params]]\nname = \"a\"\ntype = \"bool\"\nvisible_if = { nope = 1 }",
        "unknown parameter \"nope\"",
    );
    assert_error(
        "name = \"x\"\ncommand = [\"true\"]\n[[params]]\nname = \"a\"\ntype = \"int\"\ndefault = \"ten\"",
        "default",
    );
    assert_error(
        "name = \"x\"\ncommand = [\"true\"]\ntimeout = \"soon\"",
        "timeout",
    );
}

#[test]
fn sources_need_exactly_one_kind() {
    assert_error(
        "name = \"x\"\ncommand = [\"true\"]\n[[params]]\nname = \"a\"\ntype = \"choice\"\noptions = { command = [\"a\"], static = [\"b\"] }",
        "exactly one",
    );
}

#[test]
fn files_source_rejects_wildcard_dirs() {
    assert_error(
        "name = \"x\"\ncommand = [\"true\"]\n[[params]]\nname = \"a\"\ntype = \"path\"\noptions = { files = { root = \"/srv/*\", glob = \"*\" } }",
        "wildcard",
    );
}

#[test]
fn server_config_defaults_and_overrides() {
    let d = TempDir::new();
    let cfg = ServerConfig::load(&d.0).unwrap();
    assert_eq!(cfg.listen.to_string(), "127.0.0.1:7070");
    assert_eq!(cfg.runner.max_concurrent, 16);

    fs::write(
        d.0.join("server.toml"),
        "listen = \"0.0.0.0:9000\"\ndata_dir = \"/tmp/x\"\n[runner]\nmax_concurrent = 2\n",
    )
    .unwrap();
    let cfg = ServerConfig::load(&d.0).unwrap();
    assert_eq!(cfg.listen.port(), 9000);
    assert_eq!(cfg.runner.max_concurrent, 2);
    assert_eq!(cfg.data_dir, PathBuf::from("/tmp/x"));
}

#[test]
fn example_config_is_valid() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/config");
    let loaded = load_scripts(&dir);
    assert!(loaded.errors.is_empty(), "{:#?}", loaded.errors);
    assert!(!loaded.scripts.is_empty());
}

#[test]
fn auth_config_modes() {
    let d = TempDir::new();
    let cfg = ServerConfig::load(&d.0).unwrap();
    assert_eq!(cfg.auth.mode, AuthMode::None);
    assert_eq!(cfg.auth.token_default_days, 90);
    assert_eq!(cfg.auth.token_inactivity_days, 30);
    assert_eq!(cfg.auth.session_idle.as_secs(), 7 * 86400);

    fs::write(
        d.0.join("server.toml"),
        "[auth]\nmode = \"local\"\nsession_idle = \"2h\"\ntoken_max_days = 30\n",
    )
    .unwrap();
    let cfg = ServerConfig::load(&d.0).unwrap();
    assert_eq!(cfg.auth.mode, AuthMode::Local);
    assert_eq!(cfg.auth.session_idle.as_secs(), 7200);
    assert_eq!(cfg.auth.token_max_days, 30);

    fs::write(
        d.0.join("server.toml"),
        "[auth]\nmode = \"proxy\"\n[auth.proxy]\ntrusted_proxies = [\"10.0.0.0/8\"]\ngroups_header = \"Remote-Groups\"\n",
    )
    .unwrap();
    let cfg = ServerConfig::load(&d.0).unwrap();
    assert_eq!(cfg.auth.mode, AuthMode::Proxy);
    assert!(cfg.auth.proxy.trusted_proxies[0].contains("10.9.9.9".parse().unwrap()));
    assert_eq!(cfg.auth.proxy.user_header, "X-Forwarded-User");
    assert_eq!(cfg.auth.proxy.groups_header, "Remote-Groups");

    // Proxy mode without trusted proxies would trust anyone's headers.
    fs::write(d.0.join("server.toml"), "[auth]\nmode = \"proxy\"\n").unwrap();
    assert!(
        ServerConfig::load(&d.0)
            .unwrap_err()
            .contains("trusted_proxies")
    );
    fs::write(d.0.join("server.toml"), "[auth]\nmode = \"ldap\"\n").unwrap();
    assert!(ServerConfig::load(&d.0).is_err());
    fs::write(d.0.join("server.toml"), "[auth]\nsession_idle = \"soon\"\n").unwrap();
    assert!(ServerConfig::load(&d.0).is_err());
}

#[test]
fn oidc_config() {
    let d = TempDir::new();
    fs::write(d.0.join("secret"), "s3cret\n").unwrap();
    fs::write(
        d.0.join("server.toml"),
        "public_url = \"https://cue.example.com/\"\n[auth]\nmode = \"oidc\"\n[auth.oidc]\nissuer = \"https://idp.example.com/realms/ops\"\nclient_id = \"cue\"\nclient_secret_file = \"secret\"\n",
    )
    .unwrap();
    let cfg = ServerConfig::load(&d.0).unwrap();
    assert_eq!(cfg.auth.mode, AuthMode::Oidc);
    let o = &cfg.auth.oidc;
    assert_eq!(o.username_claim, "preferred_username");
    assert_eq!(o.groups_claim, "groups");
    assert_eq!(o.scopes, vec!["openid", "profile", "email", "groups"]);
    assert_eq!(o.token_auth, TokenAuth::Basic);
    assert_eq!(o.display_name, "single sign-on");
    // Secrets are read from the file (relative to the config dir), trimmed.
    assert_eq!(o.client_secret.as_deref(), Some("s3cret"));
    assert_eq!(
        cfg.oidc_redirect_uri().as_deref(),
        Some("https://cue.example.com/api/v1/auth/oidc/callback")
    );

    let bad = |extra: &str, needle: &str| {
        fs::write(d.0.join("server.toml"), extra).unwrap();
        let e = ServerConfig::load(&d.0).unwrap_err();
        assert!(e.contains(needle), "{e:?} should mention {needle:?}");
    };
    let base = "[auth]\nmode = \"oidc\"\n[auth.oidc]\nissuer = \"https://idp.example.com\"\nclient_id = \"cue\"\nclient_secret = \"x\"\n";
    bad(base, "public_url");
    bad(
        "public_url = \"https://c\"\n[auth]\nmode = \"oidc\"\n[auth.oidc]\nclient_id = \"cue\"\nclient_secret = \"x\"\n",
        "issuer",
    );
    bad(
        "public_url = \"https://c\"\n[auth]\nmode = \"oidc\"\n[auth.oidc]\nissuer = \"https://i\"\nclient_id = \"cue\"\n",
        "client_secret",
    );
    // Plain-HTTP issuers only on loopback (tests, local IdPs) unless forced.
    bad(
        "public_url = \"https://c\"\n[auth]\nmode = \"oidc\"\n[auth.oidc]\nissuer = \"http://idp.example.com\"\nclient_id = \"cue\"\nclient_secret = \"x\"\n",
        "https",
    );
    fs::write(
        d.0.join("server.toml"),
        "public_url = \"http://127.0.0.1:7070\"\n[auth]\nmode = \"oidc\"\n[auth.oidc]\nissuer = \"http://127.0.0.1:9999\"\nclient_id = \"cue\"\nclient_secret = \"x\"\ntoken_auth = \"post\"\n",
    )
    .unwrap();
    let cfg = ServerConfig::load(&d.0).unwrap();
    assert_eq!(cfg.auth.oidc.token_auth, TokenAuth::Post);
}
