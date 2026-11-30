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

#[test]
fn hmac_sha256_rfc4231() {
    assert_eq!(
        hmac_sha256_hex(&[0x0b; 20], b"Hi There"),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    assert_eq!(
        hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    // Keys longer than the block size are hashed first (RFC 4231 case 6).
    assert_eq!(
        hmac_sha256_hex(
            &[0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First"
        ),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
}
