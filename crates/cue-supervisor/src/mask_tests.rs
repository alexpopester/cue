use super::*;

fn run(m: &mut Masker, chunks: &[&str]) -> String {
    let mut out = Vec::new();
    for c in chunks {
        out.extend(m.feed(c.as_bytes()));
    }
    out.extend(m.flush());
    String::from_utf8(out).unwrap()
}

#[test]
fn masks_whole_occurrences() {
    let mut m = Masker::new(&["hunter2".into()]);
    assert_eq!(run(&mut m, &["pw=hunter2 ok hunter2"]), "pw=•••• ok ••••");
}

#[test]
fn masks_across_chunk_boundaries() {
    let mut m = Masker::new(&["hunter2".into()]);
    assert_eq!(run(&mut m, &["pw=hun", "te", "r2!"]), "pw=••••!");
}

#[test]
fn passes_through_without_secrets_and_keeps_partial_prefix_at_end() {
    let mut m = Masker::new(&["hunter2".into()]);
    assert_eq!(run(&mut m, &["hello ", "hunt"]), "hello hunt");
    let mut none = Masker::new(&[]);
    assert_eq!(run(&mut none, &["a", "b"]), "ab");
}

#[test]
fn ignores_trivially_short_secrets() {
    let mut m = Masker::new(&["ab".into(), "".into()]);
    assert_eq!(run(&mut m, &["abc"]), "abc");
}

#[test]
fn longest_secret_wins_on_overlap() {
    let mut m = Masker::new(&["secret".into(), "secret-long".into()]);
    assert_eq!(
        run(&mut m, &["x secret-long y secret z"]),
        "x •••• y •••• z"
    );
}

#[test]
fn feed_never_holds_more_than_needed() {
    let mut m = Masker::new(&["abcdef".into()]);
    let out = m.feed(b"0123456789");
    assert_eq!(out, b"01234"); // keeps 5 (= len-1) bytes back
}
