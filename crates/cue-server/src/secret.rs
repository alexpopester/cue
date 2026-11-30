//! Password hashing, random secrets and secret digests. Session ids and API
//! tokens are high-entropy, so a fast hash (BLAKE2b) is enough to store them;
//! passwords use argon2id.

use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use blake2::{Blake2b256, Digest};

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("OS random number generator unavailable");
    b
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `n` random bytes, hex-encoded.
pub fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("OS random number generator unavailable");
    hex(&b)
}

/// BLAKE2b-256 of a secret, hex-encoded. What the database stores.
pub fn digest(secret: &str) -> String {
    hex(&Blake2b256::digest(secret.as_bytes()))
}

/// argon2id with the crate's default (OWASP-recommended) parameters.
pub fn hash_password(password: &str) -> Result<String, String> {
    let salt: [u8; 16] = random_bytes();
    Argon2::default()
        .hash_password_with_salt(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    Argon2::default()
        .verify_password(password.as_bytes(), hash)
        .is_ok()
}

/// Spend the same time as a real verification, so unknown usernames can't be
/// told apart from wrong passwords by timing.
pub fn dummy_verify(password: &str) {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let h = DUMMY.get_or_init(|| hash_password("dummy password").unwrap_or_default());
    let _ = verify_password(password, h);
}

/// HMAC-SHA256 (RFC 2104), hex-encoded: the signature on outgoing webhooks.
pub fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let pad = |b: u8| k.map(|x| x ^ b);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(msg)
        .finalize();
    let outer = Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize();
    hex(&outer)
}

pub fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

pub struct NewToken {
    /// Public prefix, shown in listings.
    pub id: String,
    /// The full token, shown to the user exactly once.
    pub token: String,
    pub hash: String,
}

/// `cue_<8 hex id>_<48 hex secret>` (192 bits of secret).
pub fn new_api_token() -> NewToken {
    let id = random_hex(4);
    let token = format!("cue_{id}_{}", random_hex(24));
    let hash = digest(&token);
    NewToken { id, token, hash }
}

pub fn is_api_token(s: &str) -> bool {
    let mut parts = s.split('_');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some("cue"), Some(id), Some(secret), None)
            if id.len() == 8 && secret.len() == 48
                && s[4..].bytes().all(|b| b.is_ascii_hexdigit() || b == b'_')
    )
}

#[cfg(test)]
#[path = "secret_tests.rs"]
mod tests;
