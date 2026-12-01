//! When a schedule fires (DESIGN §11.1): 5-field cron with names, ranges,
//! lists and steps; `@daily`-style shorthands; `every 15m` (aligned to the
//! epoch); and one-off `at 2026-12-01T09:00`. Cron and `at` are evaluated in
//! the schedule's time zone. Wall-clock times that don't exist (DST gap) are
//! skipped; times that happen twice (DST overlap) fire once, the first time.

use crate::tz::{Tz, days_in_month, secs_to_civil};

const DAY: i64 = 86_400;
/// How far ahead to look for a match ("Feb 30" never matches).
const SEARCH_DAYS: i64 = 366 * 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum When {
    Cron(Cron),
    /// Every N seconds, at multiples of N since the Unix epoch.
    Every(i64),
    /// One-off local wall-clock time (seconds since the epoch, local).
    At(i64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    minutes: u64,
    hours: u32,
    dom: u32,
    months: u16,
    dow: u8,
    dom_star: bool,
    dow_star: bool,
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

struct Field {
    name: &'static str,
    min: u32,
    max: u32,
    names: &'static [&'static str],
}

fn value(f: &Field, s: &str) -> Result<u32, String> {
    let lower = s.to_ascii_lowercase();
    if let Some(i) = f.names.iter().position(|n| *n == lower) {
        // Month names start at 1, day names at 0.
        return Ok(i as u32 + if f.name == "month" { 1 } else { 0 });
    }
    let v: u32 = s
        .parse()
        .map_err(|_| format!("{}: {s:?} is not a number", f.name))?;
    if v < f.min || v > f.max {
        return Err(format!(
            "{}: {v} is out of range {}-{}",
            f.name, f.min, f.max
        ));
    }
    Ok(v)
}

/// Parse one cron field into a bitset; also reports whether it was `*`.
fn field(f: &Field, s: &str) -> Result<(u64, bool), String> {
    let mut bits = 0u64;
    for item in s.split(',') {
        let (range, step) = match item.split_once('/') {
            Some((r, st)) => {
                let st: u32 = st
                    .parse()
                    .map_err(|_| format!("{}: bad step {st:?}", f.name))?;
                if st == 0 {
                    return Err(format!("{}: step must be at least 1", f.name));
                }
                (r, st)
            }
            None => (item, 1),
        };
        let (lo, hi) = if range == "*" {
            (f.min, f.max)
        } else if let Some((a, b)) = range.split_once('-') {
            let (a, b) = (value(f, a)?, value(f, b)?);
            if a > b {
                return Err(format!("{}: range {range:?} goes backwards", f.name));
            }
            (a, b)
        } else {
            let a = value(f, range)?;
            // `5/15` means 5, 20, 35, 50.
            (a, if item.contains('/') { f.max } else { a })
        };
        let mut v = lo;
        while v <= hi {
            bits |= 1 << v;
            v += step;
        }
    }
    Ok((bits, s == "*"))
}

impl Cron {
    fn parse(s: &str) -> Result<Self, String> {
        let parts: Vec<&str> = s.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(format!(
                "cron needs 5 fields (minute hour day-of-month month day-of-week), got {}",
                parts.len()
            ));
        }
        let fields = [
            Field {
                name: "minute",
                min: 0,
                max: 59,
                names: &[],
            },
            Field {
                name: "hour",
                min: 0,
                max: 23,
                names: &[],
            },
            Field {
                name: "day of month",
                min: 1,
                max: 31,
                names: &[],
            },
            Field {
                name: "month",
                min: 1,
                max: 12,
                names: &MONTHS,
            },
            Field {
                name: "day of week",
                min: 0,
                max: 7,
                names: &DAYS,
            },
        ];
        let mut out = [(0u64, false); 5];
        for (i, (f, p)) in fields.iter().zip(&parts).enumerate() {
            out[i] = field(f, p)?;
        }
        // Day of week 7 is Sunday, like 0.
        let mut dow = out[4].0;
        if dow & (1 << 7) != 0 {
            dow = (dow & !(1 << 7)) | 1;
        }
        Ok(Cron {
            minutes: out[0].0,
            hours: out[1].0 as u32,
            dom: out[2].0 as u32,
            months: out[3].0 as u16,
            dow: dow as u8,
            dom_star: out[2].1,
            dow_star: out[4].1,
        })
    }

    fn day_matches(&self, month: u32, day: u32, weekday: u32) -> bool {
        if self.months & (1 << month) == 0 {
            return false;
        }
        let dom = self.dom & (1 << day) != 0;
        let dow = self.dow & (1 << weekday) != 0;
        match (self.dom_star, self.dow_star) {
            (true, true) => true,
            (true, false) => dow,
            (false, true) => dom,
            // Classic cron: both restricted means either may match.
            (false, false) => dom || dow,
        }
    }

    fn next_after(&self, after: i64, tz: &Tz) -> Option<i64> {
        let local_now = after + i64::from(tz.offset_at(after));
        // Start a day early: the local date can differ around offset changes.
        let first_day = local_now.div_euclid(DAY) - 1;
        for d in first_day..first_day + SEARCH_DAYS {
            let c = secs_to_civil(d * DAY);
            if !self.day_matches(c.month, c.day, c.weekday) {
                continue;
            }
            for h in (0..24).filter(|h| self.hours & (1 << h) != 0) {
                for m in (0..60).filter(|m| self.minutes & (1u64 << m) != 0) {
                    let local = d * DAY + i64::from(h) * 3600 + i64::from(m) * 60;
                    if let Some(utc) = tz.local_to_utc(local)
                        && utc > after
                    {
                        return Some(utc);
                    }
                }
            }
        }
        None
    }
}

/// `2026-12-01T09:00[:00]` (also with a space) as seconds of local civil time.
pub fn parse_at(s: &str) -> Result<i64, String> {
    let err = || format!("at: expected a date and time like 2026-12-01T09:00, got {s:?}");
    let (date, time) = s.split_once(['T', ' ']).ok_or_else(err)?;
    let d: Vec<&str> = date.split('-').collect();
    let t: Vec<&str> = time.split(':').collect();
    if d.len() != 3 || !(2..=3).contains(&t.len()) {
        return Err(err());
    }
    let num = |s: &str| s.parse::<u32>().map_err(|_| err());
    let y = d[0].parse::<i64>().map_err(|_| err())?;
    let (mo, da) = (num(d[1])?, num(d[2])?);
    let (h, mi) = (num(t[0])?, num(t[1])?);
    let sec = if t.len() == 3 { num(t[2])? } else { 0 };
    if !(1..=12).contains(&mo)
        || da == 0
        || da > days_in_month(y, mo)
        || h > 23
        || mi > 59
        || sec > 59
    {
        return Err(err());
    }
    Ok(crate::tz::civil_to_secs(y, mo, da, h, mi, sec))
}

impl When {
    pub fn parse(s: &str) -> Result<Self, String> {
        let s = s.trim();
        if s.is_empty() {
            return Err("empty schedule".into());
        }
        if let Some(rest) = s.strip_prefix("every ") {
            let d = crate::units::parse_duration(rest.trim()).map_err(|e| format!("every: {e}"))?;
            let secs = d.as_secs() as i64;
            if secs < 1 || d.subsec_nanos() != 0 {
                return Err(
                    "every: interval must be a whole number of seconds, at least 1s".into(),
                );
            }
            return Ok(When::Every(secs));
        }
        if let Some(rest) = s.strip_prefix("at ") {
            return parse_at(rest.trim()).map(When::At);
        }
        let expr = match s {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            other if other.starts_with('@') => {
                return Err(format!(
                    "unknown shorthand {other:?} (use @hourly, @daily, @weekly, @monthly or @yearly)"
                ));
            }
            other => other,
        };
        Cron::parse(expr).map(When::Cron)
    }

    /// The next firing strictly after `after` (UTC seconds), or `None` if
    /// there is none (a past `at`, or a date that never occurs).
    pub fn next_after(&self, after: i64, tz: &Tz) -> Option<i64> {
        match self {
            When::Cron(c) => c.next_after(after, tz),
            When::Every(n) => Some((after.div_euclid(*n) + 1) * n),
            When::At(local) => {
                let utc = tz
                    .local_to_utc(*local)
                    .unwrap_or(*local - i64::from(tz.offset_at(*local)));
                (utc > after).then_some(utc)
            }
        }
    }

    pub fn is_one_off(&self) -> bool {
        matches!(self, When::At(_))
    }

    /// Interval of an `every` schedule (cron fires at most once a minute).
    pub fn min_interval_secs(&self) -> Option<i64> {
        match self {
            When::Every(n) => Some(*n),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "cron_tests.rs"]
mod tests;
