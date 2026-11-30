//! argv templates (DESIGN §6.2).
//!
//! | `{x}`       | one argv element (or substring), never split |
//! | `{x...}`    | whole element; list expands to N elements    |
//! | `{?x:text}` | whole element; included when `x` is truthy   |
//! | `{{` `}}`   | literal braces                               |

use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Element {
    /// Literal text and `{x}` references concatenated into one argument.
    Parts(Vec<Part>),
    /// `{x...}`
    Spread(String),
    /// `{?x:...}`
    Conditional { flag: String, then: Vec<Part> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Lit(String),
    Ref(String),
}

/// A parameter value as seen by the renderer.
#[derive(Debug, Clone, PartialEq)]
pub enum RenderValue {
    Scalar(String),
    List(Vec<String>),
    Bool(bool),
}

impl RenderValue {
    fn truthy(&self) -> bool {
        match self {
            Self::Scalar(s) => !s.is_empty(),
            Self::List(l) => !l.is_empty(),
            Self::Bool(b) => *b,
        }
    }
}

fn valid_name(name: &str) -> bool {
    let mut c = name.chars();
    c.next()
        .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

fn check_name(name: &str, src: &str) -> Result<String, String> {
    if valid_name(name) {
        Ok(name.to_string())
    } else {
        Err(format!(
            "invalid parameter name {name:?} in template {src:?}"
        ))
    }
}

/// Parse text containing only literals and `{x}` references.
pub fn parse_inline(src: &str) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    let mut lit = String::new();
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                lit.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                lit.push('}');
            }
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(ch) => name.push(ch),
                        None => return Err(format!("unclosed '{{' in template {src:?}")),
                    }
                }
                if name.ends_with("...") || name.starts_with('?') {
                    return Err(format!(
                        "{{{name}}} must be a whole argv element in template {src:?}"
                    ));
                }
                if !lit.is_empty() {
                    parts.push(Part::Lit(std::mem::take(&mut lit)));
                }
                parts.push(Part::Ref(check_name(&name, src)?));
            }
            '}' => return Err(format!("unmatched '}}' in template {src:?} (use '}}}}')")),
            other => lit.push(other),
        }
    }
    if !lit.is_empty() {
        parts.push(Part::Lit(lit));
    }
    Ok(parts)
}

/// Parse one argv element.
pub fn parse(src: &str) -> Result<Element, String> {
    let inner = src.strip_prefix('{').and_then(|s| s.strip_suffix('}'));
    if let Some(inner) = inner {
        if let Some(name) = inner.strip_suffix("...")
            && !inner.contains(['{', '}'])
        {
            return Ok(Element::Spread(check_name(name, src)?));
        }
        if let Some(rest) = inner.strip_prefix('?') {
            let (flag, then) = rest
                .split_once(':')
                .ok_or_else(|| format!("conditional {src:?} needs the form {{?flag:text}}"))?;
            let then = parse_inline(then)?;
            return Ok(Element::Conditional {
                flag: check_name(flag, src)?,
                then,
            });
        }
    }
    parse_inline(src).map(Element::Parts)
}

pub fn parse_all<S: AsRef<str>>(srcs: &[S]) -> Result<Vec<Element>, String> {
    srcs.iter().map(|s| parse(s.as_ref())).collect()
}

/// Every parameter name referenced by the elements.
pub fn refs(elements: &[Element]) -> BTreeSet<&str> {
    let mut out = BTreeSet::new();
    for e in elements {
        match e {
            Element::Parts(p) => out.extend(part_refs(p)),
            Element::Spread(n) => {
                out.insert(n.as_str());
            }
            Element::Conditional { flag, then } => {
                out.insert(flag.as_str());
                out.extend(part_refs(then));
            }
        }
    }
    out
}

pub fn part_refs(parts: &[Part]) -> impl Iterator<Item = &str> {
    parts.iter().filter_map(|p| match p {
        Part::Ref(n) => Some(n.as_str()),
        Part::Lit(_) => None,
    })
}

/// Render parts to one string. Absent values render empty; lists are an error.
pub fn render_string(
    parts: &[Part],
    values: &BTreeMap<String, RenderValue>,
) -> Result<String, String> {
    let mut out = String::new();
    for p in parts {
        match p {
            Part::Lit(s) => out.push_str(s),
            Part::Ref(n) => match values.get(n) {
                None => {}
                Some(RenderValue::Scalar(s)) => out.push_str(s),
                Some(RenderValue::Bool(b)) => out.push_str(if *b { "true" } else { "false" }),
                Some(RenderValue::List(_)) => {
                    return Err(format!(
                        "parameter {n:?} is a list; use {{{n}...}} as a whole argv element"
                    ));
                }
            },
        }
    }
    Ok(out)
}

/// Render elements to argv. Values are never split or shell-interpreted.
pub fn render_argv(
    elements: &[Element],
    values: &BTreeMap<String, RenderValue>,
) -> Result<Vec<String>, String> {
    let mut argv = Vec::new();
    for e in elements {
        match e {
            Element::Parts(p) => argv.push(render_string(p, values)?),
            Element::Spread(n) => match values.get(n) {
                None => {}
                Some(RenderValue::List(l)) => argv.extend(l.iter().cloned()),
                Some(RenderValue::Scalar(s)) if s.is_empty() => {}
                Some(RenderValue::Scalar(s)) => argv.push(s.clone()),
                Some(RenderValue::Bool(b)) => argv.push(b.to_string()),
            },
            Element::Conditional { flag, then } => {
                if values.get(flag).is_some_and(RenderValue::truthy) {
                    argv.push(render_string(then, values)?);
                }
            }
        }
    }
    Ok(argv)
}

#[cfg(test)]
#[path = "template_tests.rs"]
mod tests;
