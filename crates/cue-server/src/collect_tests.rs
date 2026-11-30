use super::*;
use cue_core::ids::RunId;

struct Tree(std::path::PathBuf);
impl Tree {
    fn new() -> Self {
        let t = std::env::temp_dir().join(format!("cue-collect-{}", RunId::new()));
        for d in ["root/reports/a", "root/reports/b", "outside", "dest"] {
            std::fs::create_dir_all(t.join(d)).unwrap();
        }
        std::fs::write(t.join("root/reports/a/x.pdf"), "x").unwrap();
        std::fs::write(t.join("root/reports/a/y.pdf"), "y").unwrap();
        std::fs::write(t.join("root/reports/a/notes.txt"), "n").unwrap();
        std::fs::write(t.join("root/reports/b/x.pdf"), "bx").unwrap();
        std::fs::write(t.join("outside/secret.pdf"), "s").unwrap();
        Tree(t)
    }
    fn p(&self, rel: &str) -> String {
        self.0.join(rel).to_string_lossy().into_owned()
    }
    fn roots(&self) -> Vec<std::path::PathBuf> {
        vec![self.0.join("root")]
    }
    fn dest(&self) -> std::path::PathBuf {
        self.0.join("dest")
    }
    fn dest_files(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.dest())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn copies_matches_and_exact_paths() {
    let t = Tree::new();
    let r = collect(
        &[t.p("root/reports/a/*.pdf"), t.p("root/reports/a/notes.txt")],
        &t.roots(),
        &t.dest(),
    );
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(t.dest_files(), vec!["notes.txt", "x.pdf", "y.pdf"]);
    assert_eq!(
        std::fs::read_to_string(t.dest().join("x.pdf")).unwrap(),
        "x"
    );
}

#[test]
fn name_clashes_get_a_suffix() {
    let t = Tree::new();
    let r = collect(
        &[t.p("root/reports/a/x.pdf"), t.p("root/reports/b/x.pdf")],
        &t.roots(),
        &t.dest(),
    );
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(t.dest_files(), vec!["x-1.pdf", "x.pdf"]);
    assert_eq!(
        std::fs::read_to_string(t.dest().join("x-1.pdf")).unwrap(),
        "bx"
    );
}

#[test]
fn refuses_paths_outside_the_roots() {
    let t = Tree::new();
    // Directly outside, and via `..` (e.g. from a parameter value).
    let r = collect(
        &[t.p("outside/*.pdf"), t.p("root/../outside/secret.pdf")],
        &t.roots(),
        &t.dest(),
    );
    assert_eq!(r.errors.len(), 2, "{:?}", r.errors);
    assert!(
        r.errors.iter().all(|e| e.contains("allowed_collect_roots")),
        "{:?}",
        r.errors
    );
    // Via a symlink inside the root that points out.
    std::os::unix::fs::symlink(
        t.0.join("outside/secret.pdf"),
        t.0.join("root/reports/a/link.pdf"),
    )
    .unwrap();
    let r = collect(&[t.p("root/reports/a/*.pdf")], &t.roots(), &t.dest());
    assert!(
        r.errors.iter().any(|e| e.contains("link.pdf")),
        "{:?}",
        r.errors
    );
    assert!(!t.dest_files().contains(&"link.pdf".to_string()));
    assert!(
        t.dest_files().contains(&"x.pdf".to_string()),
        "the rest is still copied"
    );
}

#[test]
fn needs_configured_roots_and_reports_misses() {
    let t = Tree::new();
    let r = collect(&[t.p("root/reports/a/*.pdf")], &[], &t.dest());
    assert!(
        r.errors[0].contains("allowed_collect_roots"),
        "{:?}",
        r.errors
    );
    assert!(t.dest_files().is_empty());
    let r = collect(
        &[t.p("root/reports/a/*.doc"), t.p("root/missing/x.pdf")],
        &t.roots(),
        &t.dest(),
    );
    assert_eq!(r.errors.len(), 2, "{:?}", r.errors);
    assert!(r.errors[0].contains("matched nothing"), "{:?}", r.errors);
}
