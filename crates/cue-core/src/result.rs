//! The run result card (DESIGN §8.2): what a script writes to
//! `$RUN_RESULT_JSON`. Validated strictly and size-capped, because it is
//! shown in the UI and stored in the database.

use serde_json::{Map, Value};

pub const MAX_RESULT_BYTES: usize = 64 * 1024;
const MAX_TEXT: usize = 1000;
const MAX_FIELDS: usize = 100;
const MAX_LINKS: usize = 20;
pub const STATUSES: [&str; 4] = ["ok", "warning", "error", "info"];

fn text(v: &Value, what: &str, max: usize) -> Result<String, String> {
    match v.as_str() {
        Some(s) if s.chars().count() <= max => Ok(s.to_string()),
        Some(_) => Err(format!("{what} is longer than {max} characters")),
        None => Err(format!("{what} must be a string")),
    }
}

/// Parse and validate a result file; returns the normalized JSON.
pub fn parse_result(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() > MAX_RESULT_BYTES {
        return Err("result is larger than 64 KB".into());
    }
    let v: Value =
        serde_json::from_slice(bytes).map_err(|e| format!("result is not valid JSON: {e}"))?;
    let Value::Object(obj) = v else {
        return Err("result must be a JSON object".into());
    };
    let mut out = Map::new();
    for (k, v) in obj {
        match k.as_str() {
            "summary" => {
                out.insert(k, Value::String(text(&v, "summary", MAX_TEXT)?));
            }
            "status" => {
                let s = v.as_str().unwrap_or("");
                if !STATUSES.contains(&s) {
                    return Err(format!("status must be one of {}", STATUSES.join(", ")));
                }
                out.insert(k, v);
            }
            "fields" => {
                let Value::Object(fields) = v else {
                    return Err("fields must be an object".into());
                };
                if fields.len() > MAX_FIELDS {
                    return Err(format!("fields has more than {MAX_FIELDS} entries"));
                }
                for (name, fv) in &fields {
                    if name.chars().count() > 64 {
                        return Err(format!("field name {name:?} is longer than 64 characters"));
                    }
                    match fv {
                        Value::String(_) => {
                            text(fv, &format!("field {name:?}"), MAX_TEXT)?;
                        }
                        Value::Number(_) | Value::Bool(_) | Value::Null => {}
                        _ => {
                            return Err(format!(
                                "field {name:?} must be a string, number or boolean, not nested"
                            ));
                        }
                    }
                }
                out.insert(k, Value::Object(fields));
            }
            "links" => {
                let Value::Array(links) = v else {
                    return Err("links must be an array".into());
                };
                if links.len() > MAX_LINKS {
                    return Err(format!("links has more than {MAX_LINKS} entries"));
                }
                let mut clean = Vec::new();
                for (i, l) in links.iter().enumerate() {
                    let label = text(
                        l.get("label").unwrap_or(&Value::Null),
                        &format!("links[{i}].label"),
                        200,
                    )?;
                    let url = l.get("url").and_then(Value::as_str).unwrap_or("");
                    let ok = (url.starts_with("https://") || url.starts_with("http://"))
                        && url.len() <= 2000
                        && !url.contains(char::is_whitespace);
                    if !ok {
                        return Err(format!("links[{i}].url must be an http(s) URL"));
                    }
                    clean.push(serde_json::json!({ "label": label, "url": url }));
                }
                out.insert(k, Value::Array(clean));
            }
            other => {
                return Err(format!(
                    "unknown key {other:?} (allowed: summary, status, fields, links)"
                ));
            }
        }
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
#[path = "result_tests.rs"]
mod tests;
