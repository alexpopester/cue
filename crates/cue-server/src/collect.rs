//! `collect` (DESIGN §8.1): when a run ends, copy files matching the
//! script's (rendered) absolute globs into its artifacts. Only files inside
//! `allowed_collect_roots` qualify, checked after resolving symlinks and
//! `..`, so neither a parameter value nor a planted symlink can reach
//! anything else. Wildcards apply to the last path segment only.

use std::path::{Path, PathBuf};

const MAX_FILES: usize = 200;
const MAX_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct CollectReport {
    pub copied: Vec<String>,
    pub errors: Vec<String>,
}

/// A destination name in `dest` that isn't taken yet: `x.pdf`, `x-1.pdf`, ...
fn free_name(dest: &Path, name: &str) -> PathBuf {
    let first = dest.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (1..)
        .map(|i| dest.join(format!("{stem}-{i}{ext}")))
        .find(|p| !p.exists())
        .expect("an unused name exists")
}

pub fn collect(patterns: &[String], roots: &[PathBuf], dest: &Path) -> CollectReport {
    let mut r = CollectReport::default();
    if patterns.is_empty() {
        return r;
    }
    let roots: Vec<PathBuf> = roots.iter().filter_map(|p| p.canonicalize().ok()).collect();
    if roots.is_empty() {
        r.errors.push(
            "collect is configured but server.toml has no (existing) allowed_collect_roots".into(),
        );
        return r;
    }
    let inside = |p: &Path| roots.iter().any(|root| p.starts_with(root));
    let mut bytes = 0u64;
    for pat in patterns {
        let (dir, glob) = cue_core::glob::split(pat);
        let Ok(dir) = Path::new(&dir).canonicalize() else {
            r.errors
                .push(format!("{pat}: matched nothing (no such directory)"));
            continue;
        };
        if !inside(&dir) {
            r.errors
                .push(format!("{pat}: outside allowed_collect_roots"));
            continue;
        }
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| cue_core::glob::matches(&glob, n))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        if names.is_empty() {
            r.errors.push(format!("{pat}: matched nothing"));
            continue;
        }
        for name in names {
            let Ok(real) = dir.join(&name).canonicalize() else {
                continue;
            };
            if !inside(&real) {
                r.errors.push(format!(
                    "{}: points outside allowed_collect_roots",
                    dir.join(&name).display()
                ));
                continue;
            }
            let Ok(meta) = std::fs::metadata(&real) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            if r.copied.len() >= MAX_FILES || bytes + meta.len() > MAX_BYTES {
                r.errors.push(format!(
                    "stopped at {MAX_FILES} files / {} MB",
                    MAX_BYTES / (1024 * 1024)
                ));
                return r;
            }
            let target = free_name(dest, &name);
            match std::fs::copy(&real, &target) {
                Ok(n) => {
                    bytes += n;
                    r.copied.push(
                        target
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
                Err(e) => r.errors.push(format!("{}: {e}", real.display())),
            }
        }
    }
    r
}

#[cfg(test)]
#[path = "collect_tests.rs"]
mod tests;
