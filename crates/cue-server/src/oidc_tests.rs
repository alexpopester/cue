use super::*;
use cue_core::config::OidcConfig;
use serde_json::json;

fn cfg() -> OidcConfig {
    OidcConfig {
        issuer: "https://idp.example.com/realms/ops".into(),
        client_id: "cue".into(),
        client_secret: Some("s3cr:et".into()),
        ..Default::default()
    }
}

fn disc() -> Discovery {
    Discovery::parse(
        &json!({
            "issuer": "https://idp.example.com/realms/ops",
            "authorization_endpoint": "https://idp.example.com/auth?kc=1",
            "token_endpoint": "https://idp.example.com/token",
            "userinfo_endpoint": "https://idp.example.com/userinfo",
            "end_session_endpoint": "https://idp.example.com/logout"
        })
        .to_string(),
        "https://idp.example.com/realms/ops",
    )
    .unwrap()
}

#[test]
fn base64url_roundtrip() {
    for data in [
        &b""[..],
        b"f",
        b"fo",
        b"foo",
        b"foob",
        b"\xff\xfe\x00binary",
    ] {
        assert_eq!(b64url_decode(&b64url_encode(data)).unwrap(), data);
    }
    assert_eq!(b64url_encode(b"\xfb\xff"), "-_8");
    assert_eq!(b64url_decode("-_8").unwrap(), b"\xfb\xff");
    assert!(b64url_decode("a").is_none(), "impossible length");
    assert!(
        b64url_decode("ab+c").is_none(),
        "standard alphabet rejected"
    );
    assert_eq!(b64_std(b"cue:s3cr%3Aet"), "Y3VlOnMzY3IlM0FldA==");
}

#[test]
fn pkce_matches_rfc7636_example() {
    assert_eq!(
        pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn form_encoding() {
    assert_eq!(form_encode("a b&c=d/é~"), "a%20b%26c%3Dd%2F%C3%A9~");
    assert_eq!(
        query_param("code=abc%20d&state=x%2By&plus=a+b", "code").as_deref(),
        Some("abc d")
    );
    assert_eq!(
        query_param("code=1&state=x%2By", "state").as_deref(),
        Some("x+y")
    );
    assert_eq!(query_param("plus=a+b", "plus").as_deref(), Some("a b"));
    assert!(query_param("code=1", "state").is_none());
}

#[test]
fn discovery_must_match_issuer() {
    let d = disc();
    assert_eq!(d.token_endpoint, "https://idp.example.com/token");
    assert_eq!(
        d.userinfo_endpoint.as_deref(),
        Some("https://idp.example.com/userinfo")
    );
    let wrong = json!({"issuer": "https://evil.example.com", "authorization_endpoint": "a", "token_endpoint": "t"});
    assert!(
        Discovery::parse(&wrong.to_string(), "https://idp.example.com/realms/ops")
            .unwrap_err()
            .contains("issuer")
    );
    // A trailing slash difference is tolerated.
    let slash = json!({"issuer": "https://idp.example.com/realms/ops/", "authorization_endpoint": "a", "token_endpoint": "t"});
    assert!(Discovery::parse(&slash.to_string(), "https://idp.example.com/realms/ops").is_ok());
}

#[test]
fn authorize_url_has_all_parameters() {
    let url = authorize_url(&disc(), &cfg(), "https://cue/cb", "st", "no", "ch");
    assert!(
        url.starts_with("https://idp.example.com/auth?kc=1&"),
        "{url}"
    );
    let q = url.split_once('?').unwrap().1;
    assert_eq!(query_param(q, "response_type").as_deref(), Some("code"));
    assert_eq!(query_param(q, "client_id").as_deref(), Some("cue"));
    assert_eq!(
        query_param(q, "redirect_uri").as_deref(),
        Some("https://cue/cb")
    );
    assert_eq!(
        query_param(q, "scope").as_deref(),
        Some("openid profile email groups")
    );
    assert_eq!(query_param(q, "state").as_deref(), Some("st"));
    assert_eq!(query_param(q, "nonce").as_deref(), Some("no"));
    assert_eq!(query_param(q, "code_challenge").as_deref(), Some("ch"));
    assert_eq!(
        query_param(q, "code_challenge_method").as_deref(),
        Some("S256")
    );
}

#[test]
fn token_request_basic_and_post() {
    let (auth, body) = token_request(&cfg(), "https://cue/cb", "the code", "verif");
    assert_eq!(auth.as_deref(), Some("Basic Y3VlOnMzY3IlM0FldA=="));
    assert_eq!(
        query_param(&body, "grant_type").as_deref(),
        Some("authorization_code")
    );
    assert_eq!(query_param(&body, "code").as_deref(), Some("the code"));
    assert_eq!(
        query_param(&body, "code_verifier").as_deref(),
        Some("verif")
    );
    assert_eq!(
        query_param(&body, "redirect_uri").as_deref(),
        Some("https://cue/cb")
    );
    assert!(query_param(&body, "client_secret").is_none());

    let mut c = cfg();
    c.token_auth = cue_core::config::TokenAuth::Post;
    let (auth, body) = token_request(&c, "https://cue/cb", "x", "v");
    assert!(auth.is_none());
    assert_eq!(query_param(&body, "client_id").as_deref(), Some("cue"));
    assert_eq!(
        query_param(&body, "client_secret").as_deref(),
        Some("s3cr:et")
    );
}

fn jwt(claims: serde_json::Value) -> String {
    format!(
        "{}.{}.sig",
        b64url_encode(br#"{"alg":"RS256"}"#),
        b64url_encode(claims.to_string().as_bytes())
    )
}

fn good_claims() -> serde_json::Value {
    json!({
        "iss": "https://idp.example.com/realms/ops",
        "aud": "cue",
        "sub": "a1b2",
        "exp": 2_000_000_000,
        "iat": 1_700_000_000,
        "nonce": "n0nce",
        "preferred_username": "alice",
        "name": "Alice A",
        "groups": ["ops", "/devs"]
    })
}

#[test]
fn id_token_validation() {
    let now = 1_800_000_000;
    let c = cfg();
    let ok = decode_id_token(&jwt(good_claims())).unwrap();
    validate_claims(&ok, &c, "n0nce", now).unwrap();

    let check = |patch: serde_json::Value, needle: &str| {
        let mut claims = good_claims();
        for (k, v) in patch.as_object().unwrap() {
            if v.is_null() {
                claims.as_object_mut().unwrap().remove(k);
            } else {
                claims[k] = v.clone();
            }
        }
        let parsed = decode_id_token(&jwt(claims)).unwrap();
        let e = validate_claims(&parsed, &c, "n0nce", now).unwrap_err();
        assert!(e.contains(needle), "{e:?} should mention {needle:?}");
    };
    check(json!({"iss": "https://evil"}), "issuer");
    check(json!({"aud": "other"}), "audience");
    check(json!({"aud": ["other", "cue"]}), "azp");
    check(json!({"exp": 1_700_000_000}), "expired");
    check(json!({"exp": null}), "expired");
    check(json!({"nonce": "replayed"}), "nonce");
    check(json!({"nonce": null}), "nonce");
    check(json!({"sub": null}), "sub");

    // Multiple audiences are fine when azp names us.
    let mut multi = good_claims();
    multi["aud"] = json!(["other", "cue"]);
    multi["azp"] = json!("cue");
    validate_claims(&decode_id_token(&jwt(multi)).unwrap(), &c, "n0nce", now).unwrap();

    assert!(decode_id_token("not-a-jwt").is_err());
    assert!(decode_id_token("a.!!!.c").is_err());
}

#[test]
fn identity_from_claims() {
    let c = cfg();
    let claims = decode_id_token(&jwt(good_claims())).unwrap();
    let id = extract_identity(&claims, None, &c).unwrap();
    assert_eq!(id.username, "alice");
    assert_eq!(id.display_name.as_deref(), Some("Alice A"));
    assert_eq!(
        id.groups,
        vec!["devs", "ops"],
        "sorted, Keycloak's leading / stripped"
    );

    // Comma-separated string groups, username falls back to sub.
    let mut other = good_claims();
    other.as_object_mut().unwrap().remove("preferred_username");
    other["groups"] = json!("b, a");
    let id = extract_identity(&decode_id_token(&jwt(other)).unwrap(), None, &c).unwrap();
    assert_eq!(id.username, "a1b2");
    assert_eq!(id.groups, vec!["a", "b"]);

    // Groups missing from the ID token come from userinfo (Authelia's default).
    let mut bare = good_claims();
    bare.as_object_mut().unwrap().remove("groups");
    let bare = decode_id_token(&jwt(bare)).unwrap();
    let ui = json!({"sub": "a1b2", "groups": ["admins"]});
    let id = extract_identity(&bare, ui.as_object(), &c).unwrap();
    assert_eq!(id.groups, vec!["admins"]);
    // ...but only if userinfo is about the same subject.
    let wrong = json!({"sub": "someone-else", "groups": ["admins"]});
    assert!(
        extract_identity(&bare, wrong.as_object(), &c)
            .unwrap_err()
            .contains("sub")
    );

    // Usernames that would collide with service tokens are refused.
    let mut svc = good_claims();
    svc["preferred_username"] = json!("service:ci");
    assert!(extract_identity(&decode_id_token(&jwt(svc)).unwrap(), None, &c).is_err());
}

#[test]
fn pending_logins_are_single_use_and_expire() {
    let p = Pending::default();
    p.insert(
        "s1".into(),
        PendingLogin {
            nonce: "n".into(),
            verifier: "v".into(),
            next: "/x".into(),
            created_ms: 1000,
        },
    );
    assert!(p.take("nope", 1001).is_none());
    let got = p.take("s1", 1001).unwrap();
    assert_eq!(got.next, "/x");
    assert!(p.take("s1", 1002).is_none(), "single use");
    p.insert(
        "s2".into(),
        PendingLogin {
            nonce: "n".into(),
            verifier: "v".into(),
            next: "/".into(),
            created_ms: 1000,
        },
    );
    assert!(p.take("s2", 1000 + PENDING_TTL_MS + 1).is_none(), "expired");
}
