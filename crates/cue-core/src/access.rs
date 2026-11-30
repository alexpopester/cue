//! Authorization model (DESIGN §10.4): groups, grants and permissions from
//! `access.toml`. Pure logic; the server evaluates it on every request.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// A per-script permission. Global permissions (admin) live on [`Principal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Perm {
    View,
    Run,
    RunInteractive,
    ViewRunsOwn,
    ViewRunsAll,
    StopRunsOwn,
    StopRunsAll,
    Schedule,
}

impl Perm {
    pub const ALL: [Perm; 8] = [
        Perm::View,
        Perm::Run,
        Perm::RunInteractive,
        Perm::ViewRunsOwn,
        Perm::ViewRunsAll,
        Perm::StopRunsOwn,
        Perm::StopRunsAll,
        Perm::Schedule,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Perm::View => "view",
            Perm::Run => "run",
            Perm::RunInteractive => "run_interactive",
            Perm::ViewRunsOwn => "view_runs:own",
            Perm::ViewRunsAll => "view_runs:all",
            Perm::StopRunsOwn => "stop_runs:own",
            Perm::StopRunsAll => "stop_runs:all",
            Perm::Schedule => "schedule",
        }
    }

    fn bit(self) -> u16 {
        1 << (self as u16)
    }
}

impl FromStr for Perm {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Perm::ALL
            .into_iter()
            .find(|p| p.as_str() == s)
            .ok_or_else(|| {
                let all: Vec<_> = Perm::ALL.iter().map(|p| p.as_str()).collect();
                format!(
                    "unknown permission {s:?} (expected one of: {})",
                    all.join(", ")
                )
            })
    }
}

impl Serialize for Perm {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Perm {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// A small set of [`Perm`]s. `:all` implies `:own`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PermSet(u16);

impl PermSet {
    pub fn all() -> Self {
        Perm::ALL.into_iter().collect()
    }
    pub fn has(self, p: Perm) -> bool {
        self.0 & p.bit() != 0
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub fn insert(&mut self, p: Perm) {
        self.0 |= p.bit();
        match p {
            Perm::ViewRunsAll => self.0 |= Perm::ViewRunsOwn.bit(),
            Perm::StopRunsAll => self.0 |= Perm::StopRunsOwn.bit(),
            _ => {}
        }
    }
    pub fn intersect(self, other: PermSet) -> PermSet {
        PermSet(self.0 & other.0)
    }
    pub fn iter(self) -> impl Iterator<Item = Perm> {
        Perm::ALL.into_iter().filter(move |p| self.has(*p))
    }
    pub fn names(self) -> Vec<&'static str> {
        self.iter().map(Perm::as_str).collect()
    }
}

impl FromIterator<Perm> for PermSet {
    fn from_iter<I: IntoIterator<Item = Perm>>(it: I) -> Self {
        let mut s = PermSet::default();
        s.extend(it);
        s
    }
}

impl Extend<Perm> for PermSet {
    fn extend<I: IntoIterator<Item = Perm>>(&mut self, it: I) {
        for p in it {
            self.insert(p);
        }
    }
}

/// Which scripts a grant or scope targets. `"*"` in `scripts` means all.
fn targets(scripts: &[String], tags: &[String], script_id: &str, script_tags: &[String]) -> bool {
    scripts.iter().any(|s| s == "*" || s == script_id)
        || tags.iter().any(|t| script_tags.contains(t))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub users: Vec<String>,
    #[serde(default)]
    pub scripts: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub permissions: Vec<Perm>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Admins {
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub users: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessConfig {
    /// Local groups: name -> members (usernames).
    #[serde(default)]
    pub groups: BTreeMap<String, Vec<String>>,
    #[serde(default, rename = "grant")]
    pub grants: Vec<Grant>,
    #[serde(default)]
    pub admins: Admins,
}

/// An authenticated user with effective groups (local + external).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    pub user: String,
    pub groups: BTreeSet<String>,
    pub admin: bool,
}

impl AccessConfig {
    pub fn parse(src: &str) -> Result<Self, String> {
        let c: AccessConfig = toml::from_str(src).map_err(|e| e.to_string())?;
        for (i, g) in c.grants.iter().enumerate() {
            let n = i + 1;
            if g.groups.is_empty() && g.users.is_empty() {
                return Err(format!("grant #{n}: needs groups or users"));
            }
            if g.scripts.is_empty() && g.tags.is_empty() {
                return Err(format!(
                    "grant #{n}: needs scripts or tags (use scripts = [\"*\"] for all scripts)"
                ));
            }
        }
        Ok(c)
    }

    /// Load `<config_dir>/access.toml`; a missing file means no grants.
    pub fn load(config_dir: &Path) -> Result<Self, String> {
        let path = config_dir.join("access.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Effective identity: `external` groups (IdP, proxy header or snapshot)
    /// merged with the local groups that list `user`.
    pub fn principal(&self, user: &str, external: &[String]) -> Principal {
        let mut groups: BTreeSet<String> = external.iter().cloned().collect();
        for (g, members) in &self.groups {
            if members.iter().any(|m| m == user) {
                groups.insert(g.clone());
            }
        }
        let admin = self.admins.users.iter().any(|u| u == user)
            || self.admins.groups.iter().any(|g| groups.contains(g));
        Principal {
            user: user.to_string(),
            groups,
            admin,
        }
    }

    /// Permissions `p` has on a script. Deny by default; admins get all.
    pub fn script_perms(&self, p: &Principal, script_id: &str, script_tags: &[String]) -> PermSet {
        if p.admin {
            return PermSet::all();
        }
        let mut set = PermSet::default();
        for g in &self.grants {
            let who = g.users.contains(&p.user) || g.groups.iter().any(|x| p.groups.contains(x));
            if who && targets(&g.scripts, &g.tags, script_id, script_tags) {
                set.extend(g.permissions.iter().copied());
            }
        }
        set
    }
}

/// Restriction carried by a service token: which scripts, which permissions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    #[serde(default)]
    pub scripts: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<Perm>,
}

impl Scope {
    pub fn perms_for(&self, script_id: &str, script_tags: &[String]) -> PermSet {
        if targets(&self.scripts, &self.tags, script_id, script_tags) {
            self.permissions.iter().copied().collect()
        } else {
            PermSet::default()
        }
    }
}

/// An IP network for `trusted_proxies`. A bare address is a /32 or /128.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    net: IpAddr,
    bits: u8,
}

impl Cidr {
    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
            v4 => v4,
        };
        match (self.net, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                prefix_eq(u32::from(n).into(), u32::from(a).into(), self.bits, 32)
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => prefix_eq(n.into(), a.into(), self.bits, 128),
            _ => false,
        }
    }
}

fn prefix_eq(n: u128, a: u128, bits: u8, width: u8) -> bool {
    if bits == 0 {
        return true;
    }
    let shift = u32::from(width - bits);
    (n >> shift) == (a >> shift)
}

impl FromStr for Cidr {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let err = || format!("invalid CIDR {s:?} (expected e.g. 10.0.0.0/8 or 127.0.0.1)");
        let (ip, bits) = match s.split_once('/') {
            Some((ip, b)) => (ip, Some(b.parse::<u8>().map_err(|_| err())?)),
            None => (s, None),
        };
        let net: IpAddr = ip.trim().parse().map_err(|_| err())?;
        let max = if net.is_ipv4() { 32 } else { 128 };
        let bits = bits.unwrap_or(max);
        if bits > max {
            return Err(err());
        }
        Ok(Cidr { net, bits })
    }
}

impl<'de> Deserialize<'de> for Cidr {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
#[path = "access_tests.rs"]
mod tests;
