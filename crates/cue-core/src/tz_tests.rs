use super::*;

/// 2026-03-29T01:00:00Z etc.
fn utc(y: i64, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
    civil_to_secs(y, mo, d, h, mi, 0)
}

#[test]
fn civil_round_trip_and_weekday() {
    assert_eq!(civil_to_secs(1970, 1, 1, 0, 0, 0), 0);
    assert_eq!(civil_to_secs(2024, 2, 29, 12, 34, 56), 1_709_210_096);
    let c = secs_to_civil(1_709_210_096);
    assert_eq!(
        (c.year, c.month, c.day, c.hour, c.minute, c.second),
        (2024, 2, 29, 12, 34, 56)
    );
    assert_eq!(c.weekday, 4, "2024-02-29 was a Thursday (0 = Sunday)");
    assert_eq!(secs_to_civil(utc(2026, 11, 30, 0, 0)).weekday, 1, "Monday");
}

#[test]
fn posix_rules_northern_hemisphere() {
    let berlin = Tz::from_posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
    assert_eq!(berlin.offset_at(utc(2026, 3, 29, 0, 59)), 3600);
    assert_eq!(berlin.offset_at(utc(2026, 3, 29, 1, 0)), 7200);
    assert_eq!(berlin.offset_at(utc(2026, 10, 25, 0, 59)), 7200);
    assert_eq!(berlin.offset_at(utc(2026, 10, 25, 1, 0)), 3600);
    let ny = Tz::from_posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
    assert_eq!(ny.offset_at(utc(2026, 3, 8, 6, 59)), -5 * 3600);
    assert_eq!(ny.offset_at(utc(2026, 3, 8, 7, 0)), -4 * 3600);
    assert_eq!(ny.offset_at(utc(2026, 11, 1, 6, 0)), -5 * 3600);
}

#[test]
fn posix_rules_southern_and_fractional() {
    // DST spans the new year.
    let syd = Tz::from_posix("AEST-10AEDT,M10.1.0,M4.1.0/3").unwrap();
    assert_eq!(syd.offset_at(utc(2026, 1, 15, 0, 0)), 11 * 3600);
    assert_eq!(syd.offset_at(utc(2026, 7, 15, 0, 0)), 10 * 3600);
    let india = Tz::from_posix("IST-5:30").unwrap();
    assert_eq!(india.offset_at(0), 5 * 3600 + 1800);
    let nepal = Tz::from_posix("<+0545>-5:45").unwrap();
    assert_eq!(nepal.offset_at(0), 5 * 3600 + 45 * 60);
    assert!(Tz::from_posix("").is_err());
    assert!(Tz::from_posix("CET-1CEST,M13.5.0,M10.5.0").is_err());
}

#[test]
fn local_to_utc_handles_gaps_and_overlaps() {
    let berlin = Tz::from_posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
    // Normal.
    assert_eq!(
        berlin.local_to_utc(utc(2026, 7, 1, 9, 0)),
        Some(utc(2026, 7, 1, 7, 0))
    );
    // 02:30 doesn't exist on spring-forward day.
    assert_eq!(berlin.local_to_utc(utc(2026, 3, 29, 2, 30)), None);
    // 02:30 happens twice on fall-back day: the first one.
    assert_eq!(
        berlin.local_to_utc(utc(2026, 10, 25, 2, 30)),
        Some(utc(2026, 10, 25, 0, 30))
    );
}

#[test]
fn names_and_fixed_offsets() {
    assert_eq!(Tz::load("UTC").unwrap().offset_at(123), 0);
    assert_eq!(Tz::load("+02:00").unwrap().offset_at(0), 7200);
    assert_eq!(Tz::load("-05:30").unwrap().offset_at(0), -(5 * 3600 + 1800));
    assert!(
        Tz::load("../../etc/passwd").is_err(),
        "no path traversal into the filesystem"
    );
    assert!(Tz::load("Not/AZone").is_err());
}

#[test]
fn system_zoneinfo_when_available() {
    // Skips quietly on machines without tzdata; CI (Ubuntu) has it.
    let Ok(berlin) = Tz::load("Europe/Berlin") else {
        eprintln!("no zoneinfo found; skipping");
        return;
    };
    // A historical transition from the table...
    assert_eq!(berlin.offset_at(utc(2000, 7, 1, 0, 0)), 7200);
    assert_eq!(berlin.offset_at(utc(2000, 1, 1, 0, 0)), 3600);
    // ...and a future one from the POSIX footer.
    assert_eq!(berlin.offset_at(utc(2040, 7, 1, 0, 0)), 7200);
    assert_eq!(berlin.offset_at(utc(2040, 1, 1, 0, 0)), 3600);
    let kolkata = Tz::load("Asia/Kolkata").unwrap();
    assert_eq!(kolkata.offset_at(utc(2030, 1, 1, 0, 0)), 19800);
}
