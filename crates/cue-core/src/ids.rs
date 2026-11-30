//! Identifiers. `RunId` is a ULID implemented in-tree (DESIGN §20):
//! 48-bit unix-millis timestamp + 80 random bits, Crockford base32.

use std::fmt;

use serde::{Deserialize, Serialize};

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Unique, time-sortable run identifier (DESIGN §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RunId(u128);

impl RunId {
    /// Monotonic within this process: ids created in the same millisecond
    /// increment the random part instead of re-rolling it (ULID spec).
    pub fn new() -> Self {
        static LAST: std::sync::Mutex<u128> = std::sync::Mutex::new(0);
        let mut buf = [0u8; 10];
        getrandom::fill(&mut buf).expect("OS randomness unavailable");
        let rand = buf.iter().fold(0u128, |acc, b| (acc << 8) | *b as u128);
        let fresh = Self::from_parts(crate::now_ms() as u64, rand);
        let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
        let id = if fresh.0 > *last { fresh.0 } else { *last + 1 };
        *last = id;
        Self(id)
    }

    pub fn from_parts(ms: u64, rand: u128) -> Self {
        let ms = (ms as u128) & ((1 << 48) - 1);
        let rand = rand & ((1 << 80) - 1);
        Self((ms << 80) | rand)
    }

    pub fn timestamp_ms(&self) -> u64 {
        (self.0 >> 80) as u64
    }
}

impl Default for RunId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = [0u8; 26];
        for (i, slot) in out.iter_mut().enumerate() {
            // 26 chars x 5 bits = 130 bits; the first char carries the top 3 bits.
            let shift = 5 * (25 - i as u32);
            *slot = CROCKFORD[((self.0 >> shift) & 0x1f) as usize];
        }
        f.write_str(std::str::from_utf8(&out).expect("ascii"))
    }
}

impl std::str::FromStr for RunId {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        if s.len() != 26 {
            return Err("run id must be 26 characters".into());
        }
        let mut v: u128 = 0;
        for (i, c) in s.bytes().enumerate() {
            let d = CROCKFORD
                .iter()
                .position(|&x| x == c.to_ascii_uppercase())
                .ok_or_else(|| format!("invalid character {:?} in run id", c as char))?;
            if i == 0 && d > 7 {
                return Err("run id overflows 128 bits".into());
            }
            v = (v << 5) | d as u128;
        }
        Ok(Self(v))
    }
}

impl Serialize for RunId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for RunId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Stable script identifier: `[a-z0-9][a-z0-9._-]*` (DESIGN §5.1).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ScriptId(String);

impl ScriptId {
    pub fn new(s: &str) -> Result<Self, String> {
        let mut chars = s.chars();
        let ok_first = chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
        let ok_rest =
            chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c));
        if ok_first && ok_rest && s.len() <= 128 {
            Ok(Self(s.to_string()))
        } else {
            Err(format!(
                "invalid script id {s:?}: use lowercase letters, digits, '.', '_' or '-', starting with a letter or digit"
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ScriptId {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        Self::new(&s)
    }
}

impl From<ScriptId> for String {
    fn from(id: ScriptId) -> String {
        id.0
    }
}

impl fmt::Display for ScriptId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Small deterministic PRNG for randomized tests (no `proptest`, DESIGN §20).
pub struct XorShift(u64);

impl XorShift {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

#[cfg(test)]
#[path = "ids_tests.rs"]
mod tests;
