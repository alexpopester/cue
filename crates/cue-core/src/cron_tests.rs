use super::*;
use crate::tz::{Tz, civil_to_secs};

fn t(y: i64, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
    civil_to_secs(y, mo, d, h, mi, 0)
}

fn next(when: &str, after: i64) -> Option<i64> {
    When::parse(when).unwrap().next_after(after, &Tz::utc())
}

#[test]
fn parse_errors_are_specific() {
    let bad = |s: &str, needle: &str| {
        let e = When::parse(s).unwrap_err();
        assert!(e.contains(needle), "{s:?}: {e:?} should mention {needle:?}");
    };
    bad("* * * *", "5 fields");
    bad("60 * * * *", "minute");
    bad("* 24 * * *", "hour");
    bad("* * 0 * *", "day of month");
    bad("* * * 13 *", "month");
    bad("* * * * 8", "day of week");
    bad("*/0 * * * *", "step");
    bad("5-1 * * * *", "range");
    bad("@sometimes", "shorthand");
    bad("every 0m", "every");
    bad("every 5 parsecs", "every");
    bad("at tomorrow", "at");
    bad("", "empty");
}

#[test]
fn weekday_mornings() {
    // Friday 2026-12-04 10:00 -> Monday 2026-12-07 09:00.
    assert_eq!(
        next("0 9 * * 1-5", t(2026, 12, 4, 10, 0)),
        Some(t(2026, 12, 7, 9, 0))
    );
    // Exactly on a match: strictly after.
    assert_eq!(
        next("0 9 * * 1-5", t(2026, 12, 7, 9, 0)),
        Some(t(2026, 12, 8, 9, 0))
    );
    assert_eq!(
        next("0 9 * * mon-fri", t(2026, 12, 4, 10, 0)),
        Some(t(2026, 12, 7, 9, 0))
    );
}

#[test]
fn steps_lists_and_names() {
    assert_eq!(
        next("*/15 * * * *", t(2026, 1, 1, 0, 7)),
        Some(t(2026, 1, 1, 0, 15))
    );
    assert_eq!(
        next("5,35 * * * *", t(2026, 1, 1, 0, 6)),
        Some(t(2026, 1, 1, 0, 35))
    );
    assert_eq!(
        next("0 0 1 jan *", t(2026, 3, 1, 0, 0)),
        Some(t(2027, 1, 1, 0, 0))
    );
    assert_eq!(
        next("0 12 * * sun", t(2026, 11, 30, 0, 0)),
        Some(t(2026, 12, 6, 12, 0))
    );
    assert_eq!(
        next("0 0 * * 7", t(2026, 11, 30, 0, 0)),
        Some(t(2026, 12, 6, 0, 0)),
        "7 = Sunday too"
    );
    assert_eq!(
        next("10-20/5 3 * * *", t(2026, 1, 1, 3, 11)),
        Some(t(2026, 1, 1, 3, 15))
    );
}

#[test]
fn day_of_month_or_day_of_week() {
    // Classic cron: when both are restricted, either matches.
    // After Mon 2026-11-30: Fri 2026-12-04 comes before the 13th.
    assert_eq!(
        next("0 0 13 * 5", t(2026, 11, 30, 0, 0)),
        Some(t(2026, 12, 4, 0, 0))
    );
    // Feb 30 never happens.
    assert_eq!(next("0 0 30 2 *", t(2026, 1, 1, 0, 0)), None);
    // Leap day.
    assert_eq!(
        next("0 0 29 2 *", t(2026, 1, 1, 0, 0)),
        Some(t(2028, 2, 29, 0, 0))
    );
}

#[test]
fn shorthands() {
    let at = t(2026, 6, 15, 13, 30);
    assert_eq!(next("@hourly", at), Some(t(2026, 6, 15, 14, 0)));
    assert_eq!(next("@daily", at), Some(t(2026, 6, 16, 0, 0)));
    assert_eq!(next("@midnight", at), Some(t(2026, 6, 16, 0, 0)));
    assert_eq!(next("@weekly", at), Some(t(2026, 6, 21, 0, 0)));
    assert_eq!(next("@monthly", at), Some(t(2026, 7, 1, 0, 0)));
    assert_eq!(next("@yearly", at), Some(t(2027, 1, 1, 0, 0)));
}

#[test]
fn every_is_aligned_to_the_epoch() {
    assert_eq!(
        next("every 15m", t(2026, 1, 1, 0, 7)),
        Some(t(2026, 1, 1, 0, 15))
    );
    assert_eq!(
        next("every 15m", t(2026, 1, 1, 0, 15)),
        Some(t(2026, 1, 1, 0, 30))
    );
    assert_eq!(
        next("every 2h", t(2026, 1, 1, 1, 0)),
        Some(t(2026, 1, 1, 2, 0))
    );
    assert_eq!(next("every 30s", 100), Some(120));
    assert_eq!(
        When::parse("every 90s").unwrap().min_interval_secs(),
        Some(90)
    );
    assert_eq!(
        When::parse("*/5 * * * *").unwrap().min_interval_secs(),
        None
    );
}

#[test]
fn at_fires_once() {
    let w = When::parse("at 2026-12-01T09:00").unwrap();
    assert_eq!(
        w.next_after(t(2026, 11, 30, 0, 0), &Tz::utc()),
        Some(t(2026, 12, 1, 9, 0))
    );
    assert_eq!(w.next_after(t(2026, 12, 1, 9, 0), &Tz::utc()), None);
    assert!(w.is_one_off());
    let secs = When::parse("at 2026-12-01T09:00:30").unwrap();
    assert_eq!(
        secs.next_after(0, &Tz::utc()),
        Some(t(2026, 12, 1, 9, 0) + 30)
    );
}

#[test]
fn local_time_and_dst() {
    let berlin = Tz::from_posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
    let daily_9 = When::parse("0 9 * * *").unwrap();
    // Winter: 09:00 CET = 08:00Z. Summer: 09:00 CEST = 07:00Z.
    assert_eq!(
        daily_9.next_after(t(2026, 1, 10, 0, 0), &berlin),
        Some(t(2026, 1, 10, 8, 0))
    );
    assert_eq!(
        daily_9.next_after(t(2026, 7, 10, 0, 0), &berlin),
        Some(t(2026, 7, 10, 7, 0))
    );
    // 02:30 doesn't exist on 2026-03-29 in Berlin: that day is skipped.
    let at_230 = When::parse("30 2 * * *").unwrap();
    assert_eq!(
        at_230.next_after(t(2026, 3, 28, 12, 0), &berlin),
        Some(t(2026, 3, 30, 0, 30))
    );
    // 02:30 happens twice on 2026-10-25: fire once (the first).
    let first = at_230.next_after(t(2026, 10, 24, 12, 0), &berlin).unwrap();
    assert_eq!(first, t(2026, 10, 25, 0, 30));
    assert_eq!(
        at_230.next_after(first, &berlin),
        Some(t(2026, 10, 26, 1, 30))
    );
    // `at` is local time too.
    let at = When::parse("at 2026-07-01T09:00").unwrap();
    assert_eq!(at.next_after(0, &berlin), Some(t(2026, 7, 1, 7, 0)));
}
