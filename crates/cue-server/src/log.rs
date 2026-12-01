//! Minimal stderr logger (replaces tracing-subscriber, DESIGN §20).

use std::sync::atomic::{AtomicBool, Ordering};

static DEBUG: AtomicBool = AtomicBool::new(false);
static JSON: AtomicBool = AtomicBool::new(false);

/// Log line format: `text` (default) or `json` (one object per line, for
/// log shippers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Text,
    Json,
}

impl std::str::FromStr for Format {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "text" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            other => Err(format!("unknown log format {other:?} (use text or json)")),
        }
    }
}

pub fn set_format(f: Format) {
    JSON.store(f == Format::Json, Ordering::Relaxed);
}

fn format() -> Format {
    if JSON.load(Ordering::Relaxed) {
        Format::Json
    } else {
        Format::Text
    }
}

/// One log line, without the newline.
pub fn line(f: Format, ts: &str, level: &str, msg: &str) -> String {
    match f {
        Format::Text => format!("{ts} {level:<5} {msg}"),
        Format::Json => serde_json::json!({
            "ts": ts,
            "level": level.to_ascii_lowercase(),
            "msg": msg,
        })
        .to_string(),
    }
}

pub fn set_debug(on: bool) {
    DEBUG.store(on, Ordering::Relaxed);
}

pub fn debug_enabled() -> bool {
    DEBUG.load(Ordering::Relaxed)
}

/// RFC 3339 UTC timestamp from unix millis (civil-from-days, H. Hinnant).
pub fn rfc3339(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, sod) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        sod / 3600,
        sod % 3600 / 60,
        sod % 60
    )
}

pub fn write(level: &str, msg: std::fmt::Arguments) {
    let ts = rfc3339(cue_core::now_ms());
    eprintln!("{}", line(format(), &ts, level, &msg.to_string()));
}

#[macro_export]
macro_rules! info { ($($t:tt)*) => { $crate::log::write("INFO", format_args!($($t)*)) } }
#[macro_export]
macro_rules! warn { ($($t:tt)*) => { $crate::log::write("WARN", format_args!($($t)*)) } }
#[macro_export]
macro_rules! debug { ($($t:tt)*) => { if $crate::log::debug_enabled() { $crate::log::write("DEBUG", format_args!($($t)*)) } } }

#[cfg(test)]
mod tests {
    #[test]
    fn line_formats() {
        use super::{Format, line};
        assert_eq!(
            line(Format::Text, "2026-11-30T12:00:00Z", "INFO", "hello"),
            "2026-11-30T12:00:00Z INFO  hello"
        );
        let j = line(
            Format::Json,
            "2026-11-30T12:00:00Z",
            "WARN",
            "a \"quoted\"\nline",
        );
        let v: serde_json::Value = serde_json::from_str(&j).unwrap();
        assert_eq!(v["ts"], "2026-11-30T12:00:00Z");
        assert_eq!(v["level"], "warn");
        assert_eq!(v["msg"], "a \"quoted\"\nline");
        assert!(!j.contains('\n'), "one line per entry");
        assert_eq!("json".parse::<Format>(), Ok(Format::Json));
        assert!("xml".parse::<Format>().is_err());
    }

    #[test]
    fn formats_rfc3339() {
        assert_eq!(super::rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(super::rfc3339(1_709_210_096_000), "2024-02-29T12:34:56Z");
    }
}
