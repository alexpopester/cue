//! Parameter values: coercion from JSON input, validation, visibility and
//! conversion to template values (DESIGN §6).

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

use crate::config::{ParamKind, Validator};
use crate::template::RenderValue;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<String>),
}

impl Value {
    pub fn render(&self) -> RenderValue {
        match self {
            Value::Bool(b) => RenderValue::Bool(*b),
            Value::Int(i) => RenderValue::Scalar(i.to_string()),
            Value::Float(f) => RenderValue::Scalar(f.to_string()),
            Value::Str(s) => RenderValue::Scalar(s.clone()),
            Value::List(l) => RenderValue::List(l.clone()),
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

/// A selectable option produced by a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opt {
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl Opt {
    pub fn new(v: &str) -> Self {
        Self {
            value: v.to_string(),
            label: None,
        }
    }
}

/// Coerce JSON input into a typed value. Errors describe the expected shape.
pub fn coerce(kind: &ParamKind, v: &serde_json::Value) -> Result<Value, String> {
    use serde_json::Value as J;
    match kind {
        ParamKind::Bool => match v {
            J::Bool(b) => Ok(Value::Bool(*b)),
            J::String(s) if s == "true" => Ok(Value::Bool(true)),
            J::String(s) if s == "false" => Ok(Value::Bool(false)),
            _ => Err("expected true or false".into()),
        },
        ParamKind::Int { .. } => match v {
            J::Number(n) => n
                .as_i64()
                .map(Value::Int)
                .ok_or_else(|| "expected a whole number".into()),
            J::String(s) => s
                .trim()
                .parse()
                .map(Value::Int)
                .map_err(|_| "expected a whole number".into()),
            _ => Err("expected a whole number".into()),
        },
        ParamKind::Float { .. } => match v {
            J::Number(n) => n
                .as_f64()
                .map(Value::Float)
                .ok_or_else(|| "expected a number".into()),
            J::String(s) => s
                .trim()
                .parse()
                .map(Value::Float)
                .map_err(|_| "expected a number".into()),
            _ => Err("expected a number".into()),
        },
        ParamKind::MultiChoice { .. } => match v {
            J::Array(items) => items
                .iter()
                .map(|i| match i {
                    J::String(s) => Ok(s.clone()),
                    J::Number(n) => Ok(n.to_string()),
                    _ => Err("expected a list of strings".to_string()),
                })
                .collect::<Result<_, _>>()
                .map(Value::List),
            _ => Err("expected a list of strings".into()),
        },
        _ => match v {
            J::String(s) => Ok(Value::Str(s.clone())),
            J::Number(n) => Ok(Value::Str(n.to_string())),
            _ => Err("expected a string".into()),
        },
    }
}

/// Like [`coerce`], but treats null, "" and [] as "no value".
pub fn coerce_opt(kind: &ParamKind, v: &serde_json::Value) -> Result<Option<Value>, String> {
    use serde_json::Value as J;
    match v {
        J::Null => Ok(None),
        J::String(s) if s.is_empty() && *kind != ParamKind::Bool => Ok(None),
        J::Array(a) if a.is_empty() => Ok(None),
        other => coerce(kind, other).map(Some),
    }
}

/// Validate a value against its type's constraints (not option membership).
pub fn check(kind: &ParamKind, pattern: Option<&regex::Regex>, v: &Value) -> Result<(), String> {
    match (kind, v) {
        (
            ParamKind::Text {
                multiline,
                min_len,
                max_len,
                validate,
                ..
            },
            Value::Str(s),
        ) => {
            let n = s.chars().count();
            if let Some(min) = min_len
                && n < *min
            {
                return Err(format!("must be at least {min} characters"));
            }
            if let Some(max) = max_len
                && n > *max
            {
                return Err(format!("must be at most {max} characters"));
            }
            if !multiline && s.contains(['\n', '\r']) {
                return Err("must be a single line".into());
            }
            if let Some(re) = pattern
                && !re.is_match(s)
            {
                return Err(format!("must match pattern {}", re.as_str()));
            }
            if let Some(val) = validate {
                check_validator(*val, s)?;
            }
            Ok(())
        }
        (ParamKind::Secret, Value::Str(_)) => Ok(()),
        (ParamKind::Int { min, max }, Value::Int(i)) => range(*i, *min, *max),
        (ParamKind::Float { min, max }, Value::Float(f)) => {
            if !f.is_finite() {
                return Err("must be a finite number".into());
            }
            range(*f, *min, *max)
        }
        (ParamKind::Bool, Value::Bool(_)) => Ok(()),
        (ParamKind::Date, Value::Str(s)) => parse_date(s)
            .map(|_| ())
            .ok_or_else(|| "expected a date like 2026-01-31".into()),
        (ParamKind::Datetime, Value::Str(s)) => {
            let ok = s
                .split_once('T')
                .is_some_and(|(d, t)| parse_date(d).is_some() && parse_time(t));
            if ok {
                Ok(())
            } else {
                Err("expected a date and time like 2026-01-31T13:45".into())
            }
        }
        (
            ParamKind::Choice { .. } | ParamKind::Path { .. } | ParamKind::File { .. },
            Value::Str(_),
        ) => Ok(()),
        (ParamKind::MultiChoice { min, max, .. }, Value::List(l)) => {
            if let Some(min) = min
                && l.len() < *min
            {
                return Err(format!("select at least {min}"));
            }
            if let Some(max) = max
                && l.len() > *max
            {
                return Err(format!("select at most {max}"));
            }
            Ok(())
        }
        (k, _) => Err(format!("wrong value type for {}", k.type_name())),
    }
}

fn range<T: PartialOrd + std::fmt::Display + Copy>(
    v: T,
    min: Option<T>,
    max: Option<T>,
) -> Result<(), String> {
    if let Some(m) = min
        && v < m
    {
        return Err(format!("must be at least {m}"));
    }
    if let Some(m) = max
        && v > m
    {
        return Err(format!("must be at most {m}"));
    }
    Ok(())
}

fn parse_date(s: &str) -> Option<(i32, u32, u32)> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i32 = s[0..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    (1..=days).contains(&d).then_some((y, m, d))
}

fn parse_time(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    let num = |p: &str, max: u32| p.len() == 2 && p.parse::<u32>().is_ok_and(|v| v <= max);
    match parts.as_slice() {
        [h, m] => num(h, 23) && num(m, 59),
        [h, m, sec] => num(h, 23) && num(m, 59) && num(sec, 59),
        _ => false,
    }
}

fn check_validator(v: Validator, s: &str) -> Result<(), String> {
    let ok = match v {
        Validator::Ipv4 => s.parse::<Ipv4Addr>().is_ok(),
        Validator::Ipv6 => s.parse::<Ipv6Addr>().is_ok(),
        Validator::Cidr => s.split_once('/').is_some_and(|(ip, bits)| {
            let bits: Option<u8> = bits.parse().ok();
            match (ip.parse::<IpAddr>(), bits) {
                (Ok(IpAddr::V4(_)), Some(b)) => b <= 32,
                (Ok(IpAddr::V6(_)), Some(b)) => b <= 128,
                _ => false,
            }
        }),
        Validator::Email => s.split_once('@').is_some_and(|(u, d)| {
            !u.is_empty()
                && d.contains('.')
                && !d.starts_with('.')
                && !d.ends_with('.')
                && !s.contains(char::is_whitespace)
        }),
        Validator::Url => {
            (s.starts_with("https://") || s.starts_with("http://"))
                && s.len() > 8
                && !s.contains(char::is_whitespace)
        }
        Validator::Hostname => {
            !s.is_empty()
                && s.len() <= 253
                && s.split('.').all(|l| {
                    !l.is_empty()
                        && l.len() <= 63
                        && !l.starts_with('-')
                        && !l.ends_with('-')
                        && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                })
        }
    };
    if ok {
        Ok(())
    } else {
        Err(format!("not a valid {}", format!("{v:?}").to_lowercase()))
    }
}

/// Is the value one of the options (or are custom values allowed)?
pub fn check_options(v: &Value, options: &[Opt], allow_custom: bool) -> Result<(), String> {
    if allow_custom {
        return Ok(());
    }
    let has = |s: &str| options.iter().any(|o| o.value == s);
    match v {
        Value::Str(s) if !has(s) => Err(format!("{s:?} is not one of the available options")),
        Value::List(l) => match l.iter().find(|s| !has(s)) {
            Some(bad) => Err(format!("{bad:?} is not one of the available options")),
            None => Ok(()),
        },
        _ => Ok(()),
    }
}

/// Evaluate `visible_if` against the values resolved so far.
/// Each key must match; an array condition matches any of its elements.
pub fn visible(
    cond: Option<&BTreeMap<String, toml::Value>>,
    values: &BTreeMap<String, Value>,
) -> bool {
    let Some(cond) = cond else { return true };
    cond.iter().all(|(k, expected)| {
        let Some(actual) = values.get(k) else {
            return false;
        };
        match expected {
            toml::Value::Array(any) => any.iter().any(|e| value_eq(actual, e)),
            e => value_eq(actual, e),
        }
    })
}

fn value_eq(actual: &Value, expected: &toml::Value) -> bool {
    match (actual, expected) {
        (Value::Str(a), toml::Value::String(b)) => a == b,
        (Value::Bool(a), toml::Value::Boolean(b)) => a == b,
        (Value::Int(a), toml::Value::Integer(b)) => a == b,
        (Value::Float(a), toml::Value::Float(b)) => a == b,
        (Value::List(a), toml::Value::String(b)) => a.contains(b),
        _ => false,
    }
}

#[cfg(test)]
#[path = "params_tests.rs"]
mod tests;
