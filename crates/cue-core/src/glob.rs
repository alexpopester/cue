//! Minimal glob support for `files` sources and `collect`: wildcards
//! (`*`, `?`) only in the final path segment.

/// Does `name` (a single path segment) match `pattern`?
pub fn matches(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) && n[ni] != '/' {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            if n[mark] == '/' {
                return false;
            }
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Split `/dir/sub/*.pdf` into (`/dir/sub`, `*.pdf`).
pub fn split(pattern: &str) -> (String, String) {
    match pattern.rsplit_once('/') {
        Some(("", file)) => ("/".into(), file.into()),
        Some((dir, file)) => (dir.into(), file.into()),
        None => (".".into(), pattern.into()),
    }
}

pub fn validate(pattern: &str) -> Result<(), String> {
    let (dir, _) = split(pattern);
    if dir.contains(['*', '?']) {
        return Err(format!(
            "{pattern:?}: wildcards are only allowed in the last path segment"
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "glob_tests.rs"]
mod tests;
