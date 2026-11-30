//! Non-cryptographic content hash for config versions (FNV-1a 64).

pub fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ *b as u64).wrapping_mul(0x100000001b3)
    })
}

pub fn hex64(v: u64) -> String {
    format!("{v:016x}")
}

#[cfg(test)]
#[path = "hash_tests.rs"]
mod tests;
