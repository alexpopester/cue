//! OS accounts for `os_user` (DESIGN §9.4): which Unix user a script runs as.
//!
//! Names are looked up in `/etc/passwd` (no NSS, so LDAP/SSSD users need the
//! numeric `uid[:gid]` form). Numeric ids work whether or not the user has
//! an entry.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// A resolved account: what the supervisor switches to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
    pub shell: String,
}

/// Check the syntax of an `os_user` value: a user name, `uid` or `uid:gid`.
pub fn validate(spec: &str) -> Result<(), String> {
    let bad = || {
        Err(format!(
            "os_user {spec:?}: expected a user name, a uid or \"uid:gid\""
        ))
    };
    if spec.is_empty() || spec.len() > 64 {
        return bad();
    }
    if let Some((u, g)) = spec.split_once(':') {
        return match (u.parse::<u32>(), g.parse::<u32>()) {
            (Ok(_), Ok(_)) => Ok(()),
            _ => bad(),
        };
    }
    let ok = spec
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '$'))
        && !spec.starts_with('-');
    if ok { Ok(()) } else { bad() }
}

/// Resolve `spec` against `/etc/passwd`.
pub fn lookup(spec: &str) -> Result<Account, String> {
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    lookup_in(&passwd, spec)
}

/// Resolve `spec` against the given passwd file contents.
pub fn lookup_in(passwd: &str, spec: &str) -> Result<Account, String> {
    validate(spec)?;
    let entries = passwd.lines().filter_map(parse_line);
    let (uid, gid) = match spec.split_once(':') {
        Some((u, g)) => (u.parse::<u32>().ok(), g.parse::<u32>().ok()),
        None => (spec.parse::<u32>().ok(), None),
    };
    match uid {
        // Numeric: use the entry for that uid if there is one, for its
        // name and home; the gid defaults to its primary group, else the uid.
        Some(uid) => {
            let found = entries.into_iter().find(|a| a.uid == uid);
            Ok(match found {
                Some(a) => Account {
                    gid: gid.unwrap_or(a.gid),
                    ..a
                },
                None => Account {
                    name: uid.to_string(),
                    uid,
                    gid: gid.unwrap_or(uid),
                    home: PathBuf::from("/"),
                    shell: String::new(),
                },
            })
        }
        None => entries
            .into_iter()
            .find(|a| a.name == spec)
            .ok_or_else(|| format!("os_user {spec:?}: no such user in /etc/passwd")),
    }
}

fn parse_line(line: &str) -> Option<Account> {
    if line.starts_with('#') {
        return None;
    }
    let f: Vec<&str> = line.split(':').collect();
    if f.len() < 7 {
        return None;
    }
    Some(Account {
        name: f[0].to_string(),
        uid: f[2].parse().ok()?,
        gid: f[3].parse().ok()?,
        home: PathBuf::from(if f[5].is_empty() { "/" } else { f[5] }),
        shell: f[6].to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &str = "\
root:x:0:0:root:/root:/bin/bash
# a comment
deploy:x:1001:1002:Deploy bot:/home/deploy:/bin/sh
broken line
nobody:x:65534:65534::/nonexistent:/usr/sbin/nologin
";

    #[test]
    fn looks_up_names() {
        let a = lookup_in(PASSWD, "deploy").unwrap();
        assert_eq!(
            a,
            Account {
                name: "deploy".into(),
                uid: 1001,
                gid: 1002,
                home: "/home/deploy".into(),
                shell: "/bin/sh".into()
            }
        );
        assert!(
            lookup_in(PASSWD, "ghost")
                .unwrap_err()
                .contains("no such user")
        );
    }

    #[test]
    fn numeric_ids_use_the_entry_when_there_is_one() {
        let a = lookup_in(PASSWD, "1001").unwrap();
        assert_eq!((a.name.as_str(), a.uid, a.gid), ("deploy", 1001, 1002));
        let a = lookup_in(PASSWD, "1001:50").unwrap();
        assert_eq!((a.uid, a.gid), (1001, 50));
        let a = lookup_in(PASSWD, "4242").unwrap();
        assert_eq!(
            (a.name.as_str(), a.uid, a.gid, a.home.to_str()),
            ("4242", 4242, 4242, Some("/"))
        );
        let a = lookup_in(PASSWD, "4242:7").unwrap();
        assert_eq!((a.uid, a.gid), (4242, 7));
    }

    #[test]
    fn rejects_malformed_values() {
        for bad in ["", "a:b", "1:", ":1", "-rf", "a b", "x/y", "1:2:3"] {
            assert!(validate(bad).is_err(), "{bad:?}");
        }
        for good in ["deploy", "svc-1", "machine$", "1000", "1000:1000"] {
            assert!(validate(good).is_ok(), "{good:?}");
        }
    }
}
