//! End-to-end OIDC login against a fake identity provider. Needs the
//! binary built with `--features oidc`.
#![cfg(feature = "oidc")]

mod common;

use common::idp::FakeIdp;
use common::{Env, Resp};
use serde_json::json;

const HELLO: &str = "name = \"Hello\"\ntags = [\"demo\"]\ncommand = [\"true\"]\n";
const OTHER: &str = "name = \"Other\"\ntags = [\"internal\"]\ncommand = [\"true\"]\n";
const ACCESS: &str =
    "[[grant]]\ngroups = [\"ops\"]\ntags = [\"demo\"]\npermissions = [\"view\", \"run\"]\n";

fn env(idp: &FakeIdp) -> Env {
    let server = format!(
        "public_url = \"http://cue.test\"\n[auth]\nmode = \"oidc\"\n[auth.oidc]\nissuer = \"{}\"\nclient_id = \"cue\"\nclient_secret = \"s3cret\"\ndisplay_name = \"Keycloak\"\n",
        idp.issuer
    );
    Env::with(&[("hello", HELLO), ("other", OTHER)], &server, ACCESS)
}

fn cookies(r: &Resp) -> Vec<String> {
    r.headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        .map(|(_, v)| v.clone())
        .collect()
}

fn cookie(r: &Resp, name: &str) -> Option<String> {
    cookies(r)
        .into_iter()
        .find(|c| c.starts_with(&format!("{name}=")))
        .map(|c| c.split(';').next().unwrap().to_string())
}

fn param(url: &str, name: &str) -> String {
    let q = url.split_once('?').unwrap().1;
    q.split('&')
        .find_map(|kv| kv.strip_prefix(&format!("{name}=")))
        .unwrap_or_else(|| panic!("{name} missing from {url}"))
        .to_string()
}

struct Started {
    state: String,
    nonce: String,
    state_cookie: String,
    location: String,
}

fn begin(env: &Env, next: &str) -> Started {
    let r = env.get(&format!("/api/v1/auth/oidc/login?next={next}"));
    assert_eq!(r.status, 302, "{}", r.body);
    let location = r.header("location").unwrap().to_string();
    let state_cookie = cookie(&r, "cue_oidc").expect("state cookie");
    let all = cookies(&r).join(" | ");
    assert!(
        all.contains("HttpOnly") && all.contains("SameSite=Lax"),
        "{all}"
    );
    Started {
        state: param(&location, "state"),
        nonce: param(&location, "nonce"),
        state_cookie,
        location,
    }
}

fn callback(env: &Env, code: &str, state: &str, cookie: Option<&str>) -> Resp {
    let path = format!("/api/v1/auth/oidc/callback?code={code}&state={state}");
    match cookie {
        Some(c) => env.request("GET", &path, None, &[("Cookie", c)]),
        None => env.get(&path),
    }
}

fn assert_login_error(r: &Resp) {
    assert_eq!(r.status, 302, "{}", r.body);
    let loc = r.header("location").unwrap();
    assert!(loc.starts_with("/login?error="), "{loc}");
    assert!(
        cookie(r, "cue_session").is_none_or(|c| c == "cue_session="),
        "no session on failure"
    );
}

#[test]
fn full_login_flow() {
    let idp = FakeIdp::start();
    let env = env(&idp);

    let info = env.get("/api/v1/auth/info").json();
    assert_eq!(info["mode"], "oidc");
    assert_eq!(info["oidc_login"], true);
    assert_eq!(info["password_login"], false);
    assert_eq!(info["oidc_display_name"], "Keycloak");
    assert_eq!(env.get("/api/v1/scripts").status, 401);

    let s = begin(&env, "%2Fruns%3Fstate%3Dfailed");
    assert!(
        s.location
            .starts_with(&format!("{}/authorize?", idp.issuer)),
        "{}",
        s.location
    );
    assert_eq!(param(&s.location, "client_id"), "cue");
    assert_eq!(param(&s.location, "code_challenge_method"), "S256");
    assert_eq!(
        param(&s.location, "redirect_uri"),
        "http%3A%2F%2Fcue.test%2Fapi%2Fv1%2Fauth%2Foidc%2Fcallback"
    );

    idp.add_code("c1", idp.claims("kate", &s.nonce, &["ops"]));
    let r = callback(&env, "c1", &s.state, Some(&s.state_cookie));
    assert_eq!(r.status, 302, "{}", r.body);
    assert_eq!(r.header("location"), Some("/runs?state=failed"));
    let session = cookie(&r, "cue_session").expect("session cookie");

    // The token request used client_secret_basic and sent the PKCE verifier.
    let reqs = idp.state.lock().unwrap().token_requests.clone();
    assert_eq!(reqs.len(), 1);
    assert!(
        reqs[0].1.contains("code_verifier=") && reqs[0].1.contains("grant_type=authorization_code")
    );

    let me = env
        .request("GET", "/api/v1/me", None, &[("Cookie", &session)])
        .json();
    assert_eq!(me["user"], "kate");
    assert_eq!(me["display_name"], "kate (SSO)");
    assert_eq!(me["kind"], "session");
    assert_eq!(me["groups"], json!(["ops"]));
    let cat = env
        .request("GET", "/api/v1/scripts", None, &[("Cookie", &session)])
        .json();
    assert_eq!(
        cat["items"].as_array().unwrap().len(),
        1,
        "grants from the groups claim"
    );

    // A state can't be replayed.
    assert_login_error(&callback(&env, "c1", &s.state, Some(&s.state_cookie)));
    // Password login is not available in this mode.
    let pw = env.post(
        "/api/v1/auth/login",
        json!({"username": "kate", "password": "x"}),
    );
    assert_eq!(pw.status, 404);
    // The user exists for token ownership and admin listings.
    let (ok, out, _) = env.cli(&["user", "list"], "");
    assert!(ok && out.contains("kate") && out.contains("oidc"), "{out}");
}

#[test]
fn state_must_match_the_browser() {
    let idp = FakeIdp::start();
    let env = env(&idp);
    let s = begin(&env, "%2F");
    idp.add_code("c2", idp.claims("kate", &s.nonce, &[]));
    // No state cookie: someone else's login link (login CSRF).
    assert_login_error(&callback(&env, "c2", &s.state, None));
    // Cookie for a different state.
    let other = begin(&env, "%2F");
    assert_login_error(&callback(&env, "c2", &s.state, Some(&other.state_cookie)));
    // Unknown state.
    assert_login_error(&callback(&env, "c2", "deadbeef", Some("cue_oidc=deadbeef")));
}

#[test]
fn bad_id_tokens_are_rejected() {
    let idp = FakeIdp::start();
    let env = env(&idp);
    let cases = [
        ("nonce", json!("someone-elses-nonce")),
        ("aud", json!("another-client")),
        ("iss", json!("http://evil.example")),
        ("exp", json!(1_000_000_000u64)),
    ];
    for (i, (claim, value)) in cases.into_iter().enumerate() {
        let s = begin(&env, "%2F");
        let mut claims = idp.claims("kate", &s.nonce, &["ops"]);
        claims[claim] = value;
        let code = format!("bad{i}");
        idp.add_code(&code, claims);
        let r = callback(&env, &code, &s.state, Some(&s.state_cookie));
        assert_login_error(&r);
    }
    // The IdP refusing the code is also a clean error.
    let s = begin(&env, "%2F");
    assert_login_error(&callback(
        &env,
        "never-issued",
        &s.state,
        Some(&s.state_cookie),
    ));
    // And the IdP reporting an error on the redirect.
    let r = env.request(
        "GET",
        &format!(
            "/api/v1/auth/oidc/callback?error=access_denied&error_description=nope&state={}",
            s.state
        ),
        None,
        &[("Cookie", &s.state_cookie)],
    );
    assert_login_error(&r);
    assert!(r.header("location").unwrap().contains("nope"));
}

#[test]
fn groups_from_userinfo_and_disabled_users() {
    let idp = FakeIdp::start();
    let env = env(&idp);
    let s = begin(&env, "%2F");
    let mut claims = idp.claims("lee", &s.nonce, &[]);
    claims.as_object_mut().unwrap().remove("groups");
    idp.add_code("c3", claims);
    idp.add_userinfo("c3", json!({"sub": "sub-lee", "groups": ["ops"]}));
    let r = callback(&env, "c3", &s.state, Some(&s.state_cookie));
    let session = cookie(&r, "cue_session").expect("session");
    let me = env
        .request("GET", "/api/v1/me", None, &[("Cookie", &session)])
        .json();
    assert_eq!(me["groups"], json!(["ops"]));

    // Disabled users can't log in through the IdP either.
    let (ok, _, err) = env.cli(&["user", "disable", "lee"], "");
    assert!(ok, "{err}");
    assert_eq!(
        env.request("GET", "/api/v1/me", None, &[("Cookie", &session)])
            .status,
        401
    );
    let s = begin(&env, "%2F");
    idp.add_code("c4", idp.claims("lee", &s.nonce, &["ops"]));
    assert_login_error(&callback(&env, "c4", &s.state, Some(&s.state_cookie)));
}

#[test]
fn unreachable_idp_does_not_stop_the_server() {
    // Grab a free port, then close it so nothing listens there.
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer = format!("http://{}", dead.local_addr().unwrap());
    drop(dead);
    let server = format!(
        "public_url = \"http://cue.test\"\n[auth]\nmode = \"oidc\"\n[auth.oidc]\nissuer = \"{issuer}\"\nclient_id = \"cue\"\nclient_secret = \"s3cret\"\n"
    );
    let env = Env::with(&[("hello", HELLO)], &server, ACCESS);
    let r = env.get("/api/v1/auth/oidc/login");
    assert_login_error(&r);
}

#[test]
fn logout_also_ends_the_idp_session() {
    let idp = FakeIdp::start();
    let env = env(&idp);
    let s = begin(&env, "%2F");
    let claims = idp.claims("kate", &s.nonce, &["ops"]);
    let id_token = common::idp::jwt(&claims);
    idp.add_code("c5", claims);
    let r = callback(&env, "c5", &s.state, Some(&s.state_cookie));
    let session = cookie(&r, "cue_session").expect("session");
    let me = env
        .request("GET", "/api/v1/me", None, &[("Cookie", &session)])
        .json();
    let csrf = me["csrf"].as_str().unwrap().to_string();

    let out = env.request(
        "POST",
        "/api/v1/auth/logout",
        None,
        &[("Cookie", &session), ("X-CSRF-Token", &csrf)],
    );
    assert_eq!(out.status, 200, "{}", out.body);
    let url = out.json()["logout_url"].as_str().unwrap().to_string();
    assert!(url.starts_with(&format!("{}/logout?", idp.issuer)), "{url}");
    assert_eq!(param(&url, "client_id"), "cue");
    assert_eq!(
        param(&url, "post_logout_redirect_uri"),
        "http%3A%2F%2Fcue.test%2Flogin"
    );
    assert_eq!(
        param(&url, "id_token_hint"),
        id_token,
        "JWT characters need no escaping"
    );
    // The Cue session is gone either way.
    assert_eq!(
        env.request("GET", "/api/v1/me", None, &[("Cookie", &session)])
            .status,
        401
    );
}

#[test]
fn configured_logout_url_for_idps_without_end_session() {
    // Authelia 4.39 has no end_session_endpoint; its portal logout is used instead.
    let idp = FakeIdp::start();
    let server = format!(
        "public_url = \"http://cue.test\"\n[auth]\nmode = \"oidc\"\n[auth.oidc]\nissuer = \"{}\"\nclient_id = \"cue\"\nclient_secret = \"s3cret\"\nlogout_url = \"https://auth.example/logout?rd=https%3A%2F%2Fcue.test%2Flogin\"\n",
        idp.issuer
    );
    let env = Env::with(&[("hello", HELLO)], &server, ACCESS);
    let s = begin(&env, "%2F");
    idp.add_code("c6", idp.claims("kate", &s.nonce, &["ops"]));
    let r = callback(&env, "c6", &s.state, Some(&s.state_cookie));
    let session = cookie(&r, "cue_session").expect("session");
    let csrf = env
        .request("GET", "/api/v1/me", None, &[("Cookie", &session)])
        .json()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let out = env.request(
        "POST",
        "/api/v1/auth/logout",
        None,
        &[("Cookie", &session), ("X-CSRF-Token", &csrf)],
    );
    assert_eq!(out.status, 200, "{}", out.body);
    assert_eq!(
        out.json()["logout_url"],
        "https://auth.example/logout?rd=https%3A%2F%2Fcue.test%2Flogin"
    );
}
