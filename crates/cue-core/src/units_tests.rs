use super::*;
use std::time::Duration;

#[test]
fn durations() {
    assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
    assert_eq!(parse_duration("15s").unwrap(), Duration::from_secs(15));
    assert_eq!(parse_duration("30m").unwrap(), Duration::from_secs(1800));
    assert_eq!(parse_duration("2h").unwrap(), Duration::from_secs(7200));
    assert_eq!(parse_duration("1d").unwrap(), Duration::from_secs(86400));
    assert_eq!(parse_duration(" 10 s ").unwrap(), Duration::from_secs(10));
    for bad in ["", "10", "s", "-5s", "1.5h", "10y", "ms"] {
        assert!(parse_duration(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn sizes() {
    assert_eq!(parse_size("512").unwrap(), 512);
    assert_eq!(parse_size("512B").unwrap(), 512);
    assert_eq!(parse_size("1KB").unwrap(), 1024);
    assert_eq!(parse_size("100MB").unwrap(), 100 * 1024 * 1024);
    assert_eq!(parse_size("2GB").unwrap(), 2 * 1024 * 1024 * 1024);
    assert_eq!(parse_size("1kb").unwrap(), 1024);
    for bad in ["", "MB", "-1KB", "1TBX", "1.5MB"] {
        assert!(parse_size(bad).is_err(), "{bad:?}");
    }
}
