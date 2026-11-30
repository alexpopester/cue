//! Human-friendly durations ("30m") and sizes ("100MB") used in config.

use std::time::Duration;

fn split_num(s: &str) -> Result<(u64, String), String> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return Err(format!("expected a number in {s:?}"));
    }
    let n = digits.parse::<u64>().map_err(|e| e.to_string())?;
    Ok((n, s[digits.len()..].to_ascii_lowercase()))
}

/// `500ms`, `15s`, `30m`, `2h`, `1d`.
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let (n, unit) = split_num(s)?;
    let ms = match unit.as_str() {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        "" => return Err(format!("duration {s:?} needs a unit (ms, s, m, h, d)")),
        other => return Err(format!("unknown duration unit {other:?} in {s:?}")),
    };
    Ok(Duration::from_millis(
        n.checked_mul(ms).ok_or("duration too large")?,
    ))
}

/// `512`, `512B`, `1KB`, `100MB`, `2GB` (binary multiples).
pub fn parse_size(s: &str) -> Result<u64, String> {
    let (n, unit) = split_num(s)?;
    let mult: u64 = match unit.as_str() {
        "" | "b" => 1,
        "kb" | "k" => 1 << 10,
        "mb" | "m" => 1 << 20,
        "gb" | "g" => 1 << 30,
        other => return Err(format!("unknown size unit {other:?} in {s:?}")),
    };
    n.checked_mul(mult).ok_or_else(|| "size too large".into())
}

#[cfg(test)]
#[path = "units_tests.rs"]
mod tests;
