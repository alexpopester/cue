//! Streaming secret masking. Secrets are replaced before output reaches
//! disk or any client (DESIGN §7.2). A tail of `longest - 1` bytes is held
//! back between chunks so a secret split across writes is still caught.

pub const MARKER: &[u8] = "••••".as_bytes();
/// Secrets shorter than this are not masked (they would mangle normal output).
pub const MIN_SECRET_LEN: usize = 3;

pub struct Masker {
    secrets: Vec<Vec<u8>>,
    carry: Vec<u8>,
    hold: usize,
}

impl Masker {
    pub fn new(secrets: &[String]) -> Self {
        let mut secrets: Vec<Vec<u8>> = secrets
            .iter()
            .filter(|s| s.len() >= MIN_SECRET_LEN)
            .map(|s| s.as_bytes().to_vec())
            .collect();
        // Longest first so overlapping secrets mask the larger span.
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        secrets.dedup();
        let hold = secrets.first().map_or(0, |s| s.len() - 1);
        Self {
            secrets,
            carry: Vec::new(),
            hold,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        if self.secrets.is_empty() {
            return bytes.to_vec();
        }
        self.carry.extend_from_slice(bytes);
        let safe = self.carry.len().saturating_sub(self.hold);
        self.process(safe)
    }

    pub fn flush(&mut self) -> Vec<u8> {
        let len = self.carry.len();
        self.process(len)
    }

    /// Emit everything before `safe`, plus any secret that starts before it.
    fn process(&mut self, safe: usize) -> Vec<u8> {
        let buf = std::mem::take(&mut self.carry);
        let mut out = Vec::with_capacity(buf.len());
        let mut i = 0;
        while i < safe {
            if let Some(s) = self.secrets.iter().find(|s| buf[i..].starts_with(s)) {
                out.extend_from_slice(MARKER);
                i += s.len();
            } else {
                out.push(buf[i]);
                i += 1;
            }
        }
        self.carry = buf[i.min(buf.len())..].to_vec();
        out
    }
}

#[cfg(test)]
#[path = "mask_tests.rs"]
mod tests;
