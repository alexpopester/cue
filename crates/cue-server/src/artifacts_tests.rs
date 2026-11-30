use super::*;
use cue_core::ids::RunId;

struct Dir(std::path::PathBuf);
impl Dir {
    fn new() -> Self {
        let d = std::env::temp_dir().join(format!("cue-art-{}", RunId::new()));
        std::fs::create_dir_all(d.join("artifacts/sub")).unwrap();
        std::fs::write(d.join("artifacts/report.txt"), "hello").unwrap();
        std::fs::write(d.join("artifacts/sub/chart.png"), [0x89, b'P', b'N', b'G']).unwrap();
        std::fs::write(d.join("output.log"), "secret-ish run output").unwrap();
        Dir(d)
    }
    fn art(&self) -> std::path::PathBuf {
        self.0.join("artifacts")
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn lists_files_recursively_with_types() {
    let d = Dir::new();
    let items = list(&d.art());
    let paths: Vec<&str> = items.iter().map(|a| a.path.as_str()).collect();
    assert_eq!(paths, vec!["report.txt", "sub/chart.png"]);
    assert_eq!(items[0].size, 5);
    assert_eq!(items[0].mime, "text/plain; charset=utf-8");
    assert_eq!(items[1].mime, "image/png");
    assert!(list(&d.0.join("missing")).is_empty());
}

#[test]
fn declared_patterns_report_missing_outputs() {
    let d = Dir::new();
    let items = list(&d.art());
    let decl = declared(
        &["*.txt".into(), "sub/*.png".into(), "*.pdf".into()],
        &items,
    );
    let found: Vec<(&str, bool)> = decl.iter().map(|x| (x.pattern.as_str(), x.found)).collect();
    assert_eq!(
        found,
        vec![("*.txt", true), ("sub/*.png", true), ("*.pdf", false)]
    );
}

#[test]
fn resolve_refuses_escapes() {
    let d = Dir::new();
    assert!(resolve(&d.art(), "report.txt").is_some());
    assert!(resolve(&d.art(), "sub/chart.png").is_some());
    for bad in [
        "../output.log",
        "sub/../../output.log",
        "/etc/passwd",
        "",
        "sub",
        "missing.txt",
        "a\0b",
    ] {
        assert!(resolve(&d.art(), bad).is_none(), "{bad:?} must not resolve");
    }
    // A symlink pointing outside the artifacts dir is refused.
    std::os::unix::fs::symlink(d.0.join("output.log"), d.art().join("sneaky.txt")).unwrap();
    assert!(resolve(&d.art(), "sneaky.txt").is_none());
    assert!(
        !list(&d.art()).iter().any(|a| a.path == "sneaky.txt"),
        "symlinks are not listed"
    );
}

#[test]
fn active_content_is_sandboxed() {
    assert!(needs_sandbox("text/html; charset=utf-8"));
    assert!(needs_sandbox("image/svg+xml"));
    assert!(!needs_sandbox("image/png"));
    assert_eq!(mime("x.csv"), "text/csv; charset=utf-8");
    assert_eq!(mime("x.PDF"), "application/pdf");
    assert_eq!(mime("noext"), "application/octet-stream");
}

#[test]
fn signed_links() {
    let s = LinkSigner::new();
    let run = RunId::new();
    let t = s.sign(run, "sub/chart.png", 10_000);
    assert_eq!(
        s.verify(&t, 9_999),
        Some((run, "sub/chart.png".to_string()))
    );
    assert_eq!(s.verify(&t, 10_001), None, "expired");
    // Tampering with any part breaks the signature.
    let (payload, mac) = t.split_once('.').unwrap();
    let other = s.sign(run, "report.txt", 10_000);
    let other_payload = other.split_once('.').unwrap().0;
    assert_eq!(s.verify(&format!("{other_payload}.{mac}"), 0), None);
    assert_eq!(
        s.verify(&format!("{payload}.{}", "0".repeat(mac.len())), 0),
        None
    );
    assert_eq!(s.verify("garbage", 0), None);
    // Another server's key doesn't verify.
    assert_eq!(LinkSigner::new().verify(&t, 0), None);
}
