use super::*;

#[test]
fn fnv1a_known_vectors() {
    assert_eq!(fnv1a64(b""), 0xcbf29ce484222325);
    assert_eq!(fnv1a64(b"a"), 0xaf63dc4c8601ec8c);
    assert_eq!(hex64(fnv1a64(b"a")), "af63dc4c8601ec8c");
}
