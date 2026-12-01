//! `os_user` file handover (DESIGN §9.4). Before the script starts, the
//! files it must write (artifacts dir, result file) or read (params file,
//! inputs) are given to its user; afterwards they are taken back so the
//! server can read and serve them, and the script's user can no longer
//! change them.
//!
//! Taking files back runs with Cue's privileges over a tree the script's
//! user controlled, so it never follows symlinks (directories are opened
//! with `O_NOFOLLOW` and walked by fd) and only touches entries that user
//! owns: a planted symlink or hard link can't make Cue chown anything else.

use std::fs;
use std::os::fd::OwnedFd;
use std::path::Path;

use cue_core::account::Account;
use cue_core::spec;
use rustix::fs::{AtFlags, Gid, Mode, OFlags, Uid};

/// How deep `take_back` follows directories inside the artifacts dir.
const MAX_DEPTH: usize = 64;

fn ids(uid: u32, gid: u32) -> (Option<Uid>, Option<Gid>) {
    (Some(Uid::from_raw(uid)), Some(Gid::from_raw(gid)))
}

/// Cue's own user, which the supervisor runs as.
pub fn current() -> (u32, u32) {
    (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    )
}

/// Whether running as `a` means switching users at all.
pub fn needs_switch(a: &Account) -> bool {
    current() != (a.uid, a.gid)
}

/// Give the script's user what it needs before it starts.
pub fn hand_over(run_dir: &Path, a: &Account) -> Result<(), String> {
    let (u, g) = ids(a.uid, a.gid);
    let chown =
        |p: &Path| rustix::fs::chown(p, u, g).map_err(|e| format!("chown {}: {e}", p.display()));
    // The run dir stays Cue's; the script may only pass through it.
    rustix::fs::chmod(run_dir, Mode::from_raw_mode(0o711))
        .map_err(|e| format!("chmod {}: {e}", run_dir.display()))?;
    chown(&run_dir.join(spec::ARTIFACTS))?;
    let result = run_dir.join(spec::RESULT);
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&result)
        .map_err(|e| format!("create {}: {e}", result.display()))?;
    chown(&result)?;
    let params = run_dir.join(spec::PARAMS);
    if params.exists() {
        chown(&params)?;
    }
    let inputs = run_dir.join(spec::INPUTS);
    if inputs.is_dir() {
        chown(&inputs)?;
        for entry in fs::read_dir(&inputs).map_err(|e| e.to_string())? {
            chown(&entry.map_err(|e| e.to_string())?.path())?;
        }
    }
    Ok(())
}

/// Take everything the script's user was given (and created) back.
pub fn take_back(run_dir: &Path, a: &Account) -> Vec<String> {
    let (me_u, me_g) = current();
    let mut errors = Vec::new();
    for name in [spec::ARTIFACTS, spec::INPUTS] {
        let dir = run_dir.join(name);
        if dir.exists()
            && let Err(e) = chown_tree(&dir, a.uid, me_u, me_g)
        {
            errors.push(format!("{}: {e}", dir.display()));
        }
    }
    // A regular file in a directory only Cue can write: safe by path, but
    // still don't follow a link.
    let result = run_dir.join(spec::RESULT);
    if let Ok(dirfd) = open_dir(run_dir) {
        let _ = chown_if_owned(&dirfd, spec::RESULT, a.uid, me_u, me_g);
    } else {
        errors.push(format!("{}: cannot open run dir", result.display()));
    }
    errors
}

fn open_dir(p: &Path) -> rustix::io::Result<OwnedFd> {
    rustix::fs::open(
        p,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

fn chown_if_owned(
    dirfd: &OwnedFd,
    name: &str,
    from_uid: u32,
    uid: u32,
    gid: u32,
) -> rustix::io::Result<()> {
    let st = rustix::fs::statat(dirfd, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if st.st_uid == from_uid {
        let (u, g) = ids(uid, gid);
        rustix::fs::chownat(dirfd, name, u, g, AtFlags::SYMLINK_NOFOLLOW)?;
    }
    Ok(())
}

/// Chown `root` and everything below it that `from_uid` owns to `uid:gid`,
/// without following symlinks.
fn chown_tree(root: &Path, from_uid: u32, uid: u32, gid: u32) -> rustix::io::Result<()> {
    let fd = open_dir(root)?;
    walk(fd, from_uid, uid, gid, 0)
}

fn walk(fd: OwnedFd, from_uid: u32, uid: u32, gid: u32, depth: usize) -> rustix::io::Result<()> {
    let (u, g) = ids(uid, gid);
    if rustix::fs::fstat(&fd)?.st_uid == from_uid {
        rustix::fs::fchown(&fd, u, g)?;
    }
    if depth >= MAX_DEPTH {
        return Ok(());
    }
    let mut names = Vec::new();
    for entry in rustix::fs::Dir::read_from(&fd)? {
        let entry = entry?;
        let name = entry.file_name().to_owned();
        if name.as_bytes() != b"." && name.as_bytes() != b".." {
            names.push(name);
        }
    }
    for name in names {
        // A directory: open it without following links and recurse by fd.
        // Anything else (or a directory swapped for a link meanwhile): chown
        // the entry itself, never its target.
        match rustix::fs::openat(
            &fd,
            name.as_c_str(),
            OFlags::RDONLY
                | OFlags::DIRECTORY
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK
                | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(sub) => walk(sub, from_uid, uid, gid, depth + 1)?,
            Err(_) => {
                let st = rustix::fs::statat(&fd, name.as_c_str(), AtFlags::SYMLINK_NOFOLLOW)?;
                if st.st_uid == from_uid {
                    rustix::fs::chownat(&fd, name.as_c_str(), u, g, AtFlags::SYMLINK_NOFOLLOW)?;
                }
            }
        }
    }
    Ok(())
}

/// Total size of regular files under `dir`, not following symlinks.
pub fn dir_size(dir: &Path) -> u64 {
    fn go(dir: &Path, depth: usize) -> u64 {
        let Ok(rd) = fs::read_dir(dir) else { return 0 };
        rd.flatten()
            .map(|e| match e.path().symlink_metadata() {
                Ok(m) if m.is_dir() && depth < MAX_DEPTH => go(&e.path(), depth + 1),
                Ok(m) if m.is_file() => m.len(),
                _ => 0,
            })
            .sum()
    }
    go(dir, 0)
}

/// Delete everything in `dir`, leaving it empty (and Cue's).
pub fn clear_dir(dir: &Path) -> std::io::Result<()> {
    fs::remove_dir_all(dir)?;
    fs::create_dir(dir)
}
