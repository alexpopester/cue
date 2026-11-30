//! Run artifacts (DESIGN §8.1): files a script leaves in `$RUN_ARTIFACTS_DIR`.
//! Listing, safe path resolution (no traversal, no symlink escapes), content
//! types, and short-lived signed download links.

use std::path::{Component, Path, PathBuf};

use cue_core::ids::RunId;
use serde::Serialize;

use crate::secret;

const MAX_LISTED: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Artifact {
    /// Relative to the artifacts dir, `/`-separated.
    pub path: String,
    pub size: u64,
    pub mime: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Declared {
    pub pattern: String,
    pub found: bool,
}

pub fn mime(path: &str) -> &'static str {
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "txt" | "log" => "text/plain; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "json" => "application/json",
        "html" | "htm" => "text/html; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        _ => "application/octet-stream",
    }
}

/// Types that can run script in a browser: served with
/// `Content-Security-Policy: sandbox` so they can't touch the Cue session.
pub fn needs_sandbox(mime: &str) -> bool {
    mime.starts_with("text/html") || mime.starts_with("image/svg")
}

/// Regular files under `dir`, sorted; symlinks are skipped.
pub fn list(dir: &Path) -> Vec<Artifact> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<Artifact>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if out.len() >= MAX_LISTED {
                return;
            }
            let Ok(t) = e.file_type() else { continue };
            let p = e.path();
            if t.is_dir() {
                walk(root, &p, out);
            } else if t.is_file() {
                let rel = p
                    .strip_prefix(root)
                    .map(|r| {
                        r.components()
                            .map(|c| c.as_os_str().to_string_lossy())
                            .collect::<Vec<_>>()
                            .join("/")
                    })
                    .unwrap_or_default();
                out.push(Artifact {
                    mime: mime(&rel),
                    size: e.metadata().map(|m| m.len()).unwrap_or(0),
                    path: rel,
                });
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out
}

/// `sub/*.png` vs `sub/chart.png`: directories compare exactly, wildcards
/// apply to the last segment only (the same rule as `glob::validate`).
fn matches_path(pattern: &str, path: &str) -> bool {
    let (pd, pf) = pattern.rsplit_once('/').unwrap_or(("", pattern));
    let (d, f) = path.rsplit_once('/').unwrap_or(("", path));
    pd == d && cue_core::glob::matches(pf, f)
}

/// Which declared `artifacts` patterns matched at least one file.
pub fn declared(patterns: &[String], items: &[Artifact]) -> Vec<Declared> {
    patterns
        .iter()
        .map(|p| Declared {
            pattern: p.clone(),
            found: items.iter().any(|a| matches_path(p, &a.path)),
        })
        .collect()
}

/// The file for `rel` inside `dir`, or `None` if it escapes the directory
/// (via `..`, absolute paths or symlinks) or isn't a regular file.
pub fn resolve(dir: &Path, rel: &str) -> Option<PathBuf> {
    if rel.is_empty() || rel.contains('\0') {
        return None;
    }
    let rel_path = Path::new(rel);
    if !rel_path
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return None;
    }
    let root = dir.canonicalize().ok()?;
    let full = root.join(rel_path).canonicalize().ok()?;
    (full.starts_with(&root) && full.is_file()).then_some(full)
}

/// Signs `(run, path, expiry)` so a link can be used without a session, for
/// a few minutes. The key is random per server start, so links die on restart.
pub struct LinkSigner {
    key: String,
}

impl Default for LinkSigner {
    fn default() -> Self {
        Self::new()
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

impl LinkSigner {
    pub fn new() -> Self {
        Self {
            key: secret::random_hex(32),
        }
    }

    fn mac(&self, payload: &str) -> String {
        // BLAKE2 is not length-extendable, so a keyed prefix is a sound MAC.
        secret::digest(&format!("{}\n{payload}", self.key))
    }

    pub fn sign(&self, run: RunId, path: &str, expires_ms: i64) -> String {
        let payload = hex(format!("{run}\n{expires_ms}\n{path}").as_bytes());
        let mac = self.mac(&payload);
        format!("{payload}.{mac}")
    }

    pub fn verify(&self, token: &str, now_ms: i64) -> Option<(RunId, String)> {
        let (payload, mac) = token.split_once('.')?;
        if !secret::ct_eq(&self.mac(payload), mac) {
            return None;
        }
        let text = String::from_utf8(unhex(payload)?).ok()?;
        let mut parts = text.splitn(3, '\n');
        let run: RunId = parts.next()?.parse().ok()?;
        let expires: i64 = parts.next()?.parse().ok()?;
        let path = parts.next()?.to_string();
        (now_ms <= expires).then_some((run, path))
    }
}

#[cfg(test)]
#[path = "artifacts_tests.rs"]
mod tests;
