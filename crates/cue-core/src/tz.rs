//! Time zones for schedules (DESIGN §11.1), without a tz crate: reads the
//! system's compiled zoneinfo (TZif v1-v4) and evaluates its POSIX TZ footer
//! for dates after the last listed transition (modern "slim" tzdata relies
//! on the footer for all future DST changes). Also accepts `UTC` and fixed
//! offsets like `+05:30`.

use std::path::PathBuf;

const DAY: i64 = 86_400;

// ---------------------------------------------------------------------------
// Civil time (proleptic Gregorian, H. Hinnant's algorithms)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 = Sunday.
    pub weekday: u32,
}

pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_to_secs(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
    days_from_civil(y, mo, d) * DAY + i64::from(h) * 3600 + i64::from(mi) * 60 + i64::from(s)
}

pub fn secs_to_civil(t: i64) -> Civil {
    let days = t.div_euclid(DAY);
    let sod = t.rem_euclid(DAY);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    Civil {
        year,
        month,
        day,
        hour: (sod / 3600) as u32,
        minute: (sod % 3600 / 60) as u32,
        second: (sod % 60) as u32,
        weekday: (days + 4).rem_euclid(7) as u32,
    }
}

pub fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

pub fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if is_leap(y) => 29,
        _ => 28,
    }
}

// ---------------------------------------------------------------------------
// POSIX TZ strings ("CET-1CEST,M3.5.0,M10.5.0/3")
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// `Jn`: day 1..=365, February 29 never counted.
    Julian1(u32),
    /// `n`: day 0..=365, leap days counted.
    Julian0(u32),
    /// `Mm.w.d`: weekday `d` (0 = Sunday) of week `w` (5 = last) of month `m`.
    Month(u32, u32, u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PosixTz {
    /// Seconds east of UTC.
    std: i32,
    dst: Option<Dst>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Dst {
    offset: i32,
    start: (Rule, i32),
    end: (Rule, i32),
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }
    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn num(&mut self) -> Option<u32> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i])
            .ok()?
            .parse()
            .ok()
    }
    fn name(&mut self) -> Option<()> {
        if self.eat(b'<') {
            while self.peek().is_some_and(|c| c != b'>') {
                self.i += 1;
            }
            return self.eat(b'>').then_some(());
        }
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        (self.i - start >= 3).then_some(())
    }
    /// `[+-]hh[:mm[:ss]]` in seconds (sign as written).
    fn hms(&mut self) -> Option<i32> {
        let neg = if self.eat(b'-') {
            true
        } else {
            self.eat(b'+');
            false
        };
        let h = self.num()? as i32;
        let m = if self.eat(b':') {
            self.num()? as i32
        } else {
            0
        };
        let s = if self.eat(b':') {
            self.num()? as i32
        } else {
            0
        };
        if h > 167 || m > 59 || s > 59 {
            return None;
        }
        let v = h * 3600 + m * 60 + s;
        Some(if neg { -v } else { v })
    }
    fn rule(&mut self) -> Option<(Rule, i32)> {
        let r = if self.eat(b'M') {
            let m = self.num()?;
            self.eat(b'.').then_some(())?;
            let w = self.num()?;
            self.eat(b'.').then_some(())?;
            let d = self.num()?;
            if !(1..=12).contains(&m) || !(1..=5).contains(&w) || d > 6 {
                return None;
            }
            Rule::Month(m, w, d)
        } else if self.eat(b'J') {
            let n = self.num()?;
            (1..=365).contains(&n).then_some(Rule::Julian1(n))?
        } else {
            let n = self.num()?;
            (n <= 365).then_some(Rule::Julian0(n))?
        };
        let time = if self.eat(b'/') {
            self.hms()?
        } else {
            2 * 3600
        };
        Some((r, time))
    }
}

impl PosixTz {
    pub fn parse(s: &str) -> Result<Self, String> {
        let err = || format!("invalid POSIX TZ string {s:?}");
        let mut p = Parser {
            s: s.as_bytes(),
            i: 0,
        };
        p.name().ok_or_else(err)?;
        // POSIX offsets are west-positive; we store east-positive.
        let std = -p.hms().ok_or_else(err)?;
        if p.peek().is_none() {
            return Ok(Self { std, dst: None });
        }
        p.name().ok_or_else(err)?;
        let offset = if p.peek().is_some_and(|c| c != b',') {
            -p.hms().ok_or_else(err)?
        } else {
            std + 3600
        };
        let (start, end) = if p.eat(b',') {
            let start = p.rule().ok_or_else(err)?;
            p.eat(b',').then_some(()).ok_or_else(err)?;
            (start, p.rule().ok_or_else(err)?)
        } else {
            // POSIX default (US rules).
            ((Rule::Month(3, 2, 0), 7200), (Rule::Month(11, 1, 0), 7200))
        };
        if p.peek().is_some() {
            return Err(err());
        }
        Ok(Self {
            std,
            dst: Some(Dst { offset, start, end }),
        })
    }

    /// The day number (days since the epoch) on which `rule` falls.
    fn rule_day(rule: Rule, year: i64) -> i64 {
        let jan1 = days_from_civil(year, 1, 1);
        match rule {
            Rule::Julian1(n) => {
                let n = i64::from(n) - 1;
                jan1 + n + i64::from(is_leap(year) && n >= 59)
            }
            Rule::Julian0(n) => jan1 + i64::from(n),
            Rule::Month(m, w, d) => {
                let first = days_from_civil(year, m, 1);
                let first_wd = (first + 4).rem_euclid(7) as u32;
                let mut day = 1 + (d + 7 - first_wd) % 7 + (w - 1) * 7;
                while day > days_in_month(year, m) {
                    day -= 7;
                }
                first + i64::from(day) - 1
            }
        }
    }

    pub fn offset_at(&self, utc: i64) -> i32 {
        let Some(dst) = self.dst else { return self.std };
        let year = secs_to_civil(utc + i64::from(self.std)).year;
        // Transition times are local wall time in the offset in force before them.
        let start =
            Self::rule_day(dst.start.0, year) * DAY + i64::from(dst.start.1) - i64::from(self.std);
        let end =
            Self::rule_day(dst.end.0, year) * DAY + i64::from(dst.end.1) - i64::from(dst.offset);
        let in_dst = if start < end {
            utc >= start && utc < end
        } else {
            utc < end || utc >= start
        };
        if in_dst { dst.offset } else { self.std }
    }
}

// ---------------------------------------------------------------------------
// TZif files and the public type
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tz {
    Fixed(i32),
    Posix(PosixTz),
    Tzif {
        times: Vec<i64>,
        /// Offset (seconds east) in effect from `times[i]`.
        offsets: Vec<i32>,
        /// Offset before the first transition.
        initial: i32,
        footer: Option<PosixTz>,
    },
}

fn be_u32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// The six counts of a TZif header at `at`: isutcnt, isstdcnt, leapcnt,
/// timecnt, typecnt, charcnt.
fn tzif_counts(b: &[u8], at: usize) -> Option<[usize; 6]> {
    let mut c = [0usize; 6];
    for (k, v) in c.iter_mut().enumerate() {
        *v = be_u32(b, at + 20 + 4 * k)? as usize;
    }
    Some(c)
}

fn parse_tzif(b: &[u8]) -> Option<Tz> {
    if b.get(0..4)? != b"TZif" {
        return None;
    }
    let version = *b.get(4)?;
    let mut counts = tzif_counts(b, 0)?;
    let mut at = 44;
    let mut time_size = 4;
    if version >= b'2' {
        // Skip the 32-bit v1 block; use the 64-bit one that follows.
        let [ut, st, leap, timecnt, typecnt, charcnt] = counts;
        at += timecnt * 4 + timecnt + typecnt * 6 + charcnt + leap * 8 + st + ut;
        counts = tzif_counts(b, at)?;
        at += 44;
        time_size = 8;
    }
    let [ut, st, leap, timecnt, typecnt, charcnt] = counts;
    if typecnt == 0 {
        return None;
    }
    let mut times = Vec::with_capacity(timecnt);
    for k in 0..timecnt {
        let p = at + k * time_size;
        times.push(if time_size == 8 {
            i64::from_be_bytes(b.get(p..p + 8)?.try_into().ok()?)
        } else {
            i64::from(be_u32(b, p)? as i32)
        });
    }
    at += timecnt * time_size;
    let idx = b.get(at..at + timecnt)?.to_vec();
    at += timecnt;
    let mut types = Vec::with_capacity(typecnt);
    for k in 0..typecnt {
        let p = at + k * 6;
        types.push((be_u32(b, p)? as i32, *b.get(p + 4)? != 0));
    }
    at += typecnt * 6 + charcnt + leap * (time_size + 4) + st + ut;
    let offsets = idx
        .iter()
        .map(|&i| types.get(i as usize).map(|t| t.0))
        .collect::<Option<Vec<_>>>()?;
    let initial = types.iter().find(|t| !t.1).unwrap_or(&types[0]).0;
    let footer = if version >= b'2' {
        let text = std::str::from_utf8(b.get(at..)?).ok()?.trim_matches('\n');
        (!text.is_empty())
            .then(|| PosixTz::parse(text).ok())
            .flatten()
    } else {
        None
    };
    Some(Tz::Tzif {
        times,
        offsets,
        initial,
        footer,
    })
}

fn zoneinfo_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("TZDIR")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    for d in [
        "/usr/share/zoneinfo",
        "/etc/zoneinfo",
        "/usr/lib/zoneinfo",
        "/usr/share/lib/zoneinfo",
    ] {
        dirs.push(PathBuf::from(d));
    }
    dirs
}

impl Tz {
    pub fn utc() -> Self {
        Tz::Fixed(0)
    }

    pub fn from_posix(s: &str) -> Result<Self, String> {
        PosixTz::parse(s).map(Tz::Posix)
    }

    /// `UTC`, a fixed offset (`+05:30`, `-08:00`) or an IANA name
    /// (`Europe/Berlin`) from the system's zoneinfo.
    pub fn load(name: &str) -> Result<Self, String> {
        if matches!(name, "UTC" | "Etc/UTC" | "Z" | "GMT" | "Etc/GMT") {
            return Ok(Tz::utc());
        }
        if let Some(rest) = name.strip_prefix('+').or_else(|| name.strip_prefix('-')) {
            let bad = || format!("invalid offset {name:?}");
            let (h, m) = rest.split_once(':').unwrap_or((rest, "0"));
            let h: i32 = h.parse().map_err(|_| bad())?;
            let m: i32 = m.parse().map_err(|_| bad())?;
            if h > 14 || m > 59 {
                return Err(bad());
            }
            let v = h * 3600 + m * 60;
            return Ok(Tz::Fixed(if name.starts_with('-') { -v } else { v }));
        }
        let valid = !name.is_empty()
            && !name.starts_with('/')
            && !name
                .split('/')
                .any(|p| p.is_empty() || p == "." || p == "..")
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'));
        if !valid {
            return Err(format!("invalid time zone name {name:?}"));
        }
        for dir in zoneinfo_dirs() {
            if let Ok(bytes) = std::fs::read(dir.join(name)) {
                return parse_tzif(&bytes)
                    .ok_or_else(|| format!("{name:?}: not a valid zoneinfo file"));
            }
        }
        Err(format!(
            "unknown time zone {name:?} (is tzdata installed? set TZDIR to its directory)"
        ))
    }

    /// Seconds east of UTC at instant `utc`.
    pub fn offset_at(&self, utc: i64) -> i32 {
        match self {
            Tz::Fixed(o) => *o,
            Tz::Posix(p) => p.offset_at(utc),
            Tz::Tzif {
                times,
                offsets,
                initial,
                footer,
            } => match times.partition_point(|&t| t <= utc) {
                0 => *initial,
                n if n == times.len() => match footer {
                    Some(f) => f.offset_at(utc),
                    None => offsets[n - 1],
                },
                n => offsets[n - 1],
            },
        }
    }

    /// The UTC instant for a local wall-clock time: `None` if it doesn't
    /// exist (spring-forward gap), the earlier instant if it happens twice.
    pub fn local_to_utc(&self, local: i64) -> Option<i64> {
        let mut candidates: Vec<i32> = [local - DAY, local, local + DAY]
            .iter()
            .map(|&t| self.offset_at(t))
            .collect();
        candidates.sort_unstable();
        candidates.dedup();
        candidates
            .into_iter()
            .map(|o| local - i64::from(o))
            .filter(|&u| i64::from(self.offset_at(u)) == local - u)
            .min()
    }
}

#[cfg(test)]
#[path = "tz_tests.rs"]
mod tests;
