use super::*;

#[test]
fn matches_star_and_question() {
    assert!(matches("*.tar.zst", "backup-1.tar.zst"));
    assert!(!matches("*.tar.zst", "backup-1.tar.gz"));
    assert!(matches("db-??.sql", "db-01.sql"));
    assert!(!matches("db-??.sql", "db-1.sql"));
    assert!(matches("*", "anything"));
    assert!(matches("a*b*c", "aXXbYYc"));
    assert!(!matches("a*b*c", "aXXbYY"));
    assert!(matches("exact", "exact"));
    assert!(!matches("exact", "exactly"));
}

#[test]
fn star_does_not_cross_directories() {
    assert!(!matches("*.csv", "sub/x.csv"));
}

#[test]
fn split_pattern_into_dir_and_file_glob() {
    assert_eq!(
        split("/var/reports/*.pdf"),
        ("/var/reports".into(), "*.pdf".into())
    );
    assert_eq!(
        split("/var/reports/a.pdf"),
        ("/var/reports".into(), "a.pdf".into())
    );
    assert_eq!(split("relative.txt"), (".".into(), "relative.txt".into()));
}

#[test]
fn rejects_wildcards_in_directories() {
    assert!(validate("/var/*/x.pdf").is_err());
    assert!(validate("/var/reports/*.pdf").is_ok());
}
