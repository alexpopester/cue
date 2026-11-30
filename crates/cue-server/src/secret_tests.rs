use super::*;

#[test]
fn password_hash_roundtrip() {
    let h = hash_password("correct horse").unwrap();
    assert!(h.starts_with("$argon2id$"), "{h}");
    assert!(verify_password("correct horse", &h));
    assert!(!verify_password("wrong horse", &h));
    assert!(!verify_password("correct horse", "not a hash"));
    assert_ne!(h, hash_password("correct horse").unwrap(), "salted");
}

#[test]
fn random_and_digest() {
    let a = random_hex(16);
    assert_eq!(a.len(), 32);
    assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(a, random_hex(16));
    assert_eq!(digest("x"), digest("x"));
    assert_ne!(digest("x"), digest("y"));
    assert_eq!(digest("x").len(), 64);
}

#[test]
fn api_token_format() {
    let t = new_api_token();
    assert!(
        t.token.starts_with(&format!("cue_{}_", t.id)),
        "{}",
        t.token
    );
    assert_eq!(t.hash, digest(&t.token));
    assert!(is_api_token(&t.token));
    assert!(!is_api_token("Bearer nope"));
    assert!(!is_api_token("cue_short"));
    assert_ne!(new_api_token().token, t.token);
}

#[test]
fn constant_time_eq_works() {
    assert!(ct_eq("abc", "abc"));
    assert!(!ct_eq("abc", "abd"));
    assert!(!ct_eq("abc", "abcd"));
}
