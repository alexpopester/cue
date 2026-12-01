//! The run directory contract shared by the server and the supervisor
//! (DESIGN §4.1). The supervisor only ever talks to the server through
//! these files and the control socket.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ids::RunId;
use crate::run::RunState;

pub const META: &str = "meta.json";
pub const SPEC: &str = "spec.json";
pub const PARAMS: &str = "params.json";
pub const FRAMES: &str = "output.frames";
pub const LOG: &str = "output.log";
pub const EXIT: &str = "exit.json";
pub const PID: &str = "supervisor.pid";
pub const SOCK: &str = "control.sock";
/// `$RUN_RESULT_JSON`: the result card a script may write.
pub const RESULT: &str = "result.json";
pub const ARTIFACTS: &str = "artifacts";
/// Files uploaded for `file` parameters.
pub const INPUTS: &str = "inputs";

/// Public run description written by the server (no secret values).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunMeta {
    pub run_id: RunId,
    pub script_id: String,
    pub script_name: String,
    pub config_hash: String,
    /// argv with secret values masked.
    pub display_argv: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub user: String,
    pub created_at: i64,
}

/// Private launch spec (mode 0600). The supervisor reads it, then deletes it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupervisorSpec {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: Option<PathBuf>,
    pub timeout_ms: Option<u64>,
    pub stop_grace_ms: u64,
    pub max_output: Option<u64>,
    /// Secret values to mask in output before it reaches disk.
    pub mask: Vec<String>,
    /// Interactive runs: run the script on a PTY of this size (DESIGN §7).
    #[serde(default)]
    pub pty: Option<PtySize>,
    /// Prefix that makes the PTY the script's controlling terminal, e.g.
    /// `["/usr/bin/cue", "pty-exec", "--"]`. Empty: run the command directly
    /// (it still gets the PTY, but Ctrl-C and `/dev/tty` won't work).
    #[serde(default)]
    pub pty_exec: Vec<String>,
    /// Size limit for the artifacts dir; the run is killed past it.
    #[serde(default)]
    pub max_artifacts: Option<u64>,
    /// Run the script as this Unix user (`os_user`). The supervisor hands
    /// the run's inputs, params file, result file and artifacts dir to it
    /// for the run, and takes them back afterwards.
    #[serde(default)]
    pub os_user: Option<crate::account::Account>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtySize {
    pub cols: u16,
    pub rows: u16,
}

/// Written last and atomically by the supervisor: the commit point of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExitInfo {
    pub state: RunState,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub started_at: i64,
    pub ended_at: i64,
    pub truncated: bool,
    /// Set when the script could not be started at all.
    pub error: Option<String>,
}

/// Control socket commands (one JSON object per line).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Control {
    Stop,
    Kill,
    Status,
    /// Keystrokes for an interactive run.
    Input {
        data: String,
    },
    /// New terminal size for an interactive run.
    Resize {
        cols: u16,
        rows: u16,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    Stdout,
    Stderr,
    Pty,
    System,
}

impl Stream {
    fn to_u8(self) -> u8 {
        match self {
            Stream::Stdout => 0,
            Stream::Stderr => 1,
            Stream::Pty => 2,
            Stream::System => 3,
        }
    }
    fn from_u8(b: u8) -> Self {
        match b {
            0 => Stream::Stdout,
            1 => Stream::Stderr,
            2 => Stream::Pty,
            _ => Stream::System,
        }
    }
}

const HEADER: usize = 1 + 8 + 4;

/// Frame format: `u8 stream | u64 ts_us (LE) | u32 len (LE) | bytes`.
pub fn write_frame(
    w: &mut impl Write,
    stream: Stream,
    ts_us: u64,
    data: &[u8],
) -> std::io::Result<()> {
    let mut header = [0u8; HEADER];
    header[0] = stream.to_u8();
    header[1..9].copy_from_slice(&ts_us.to_le_bytes());
    header[9..13].copy_from_slice(&(data.len() as u32).to_le_bytes());
    w.write_all(&header)?;
    w.write_all(data)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub stream: Stream,
    pub ts_us: u64,
    /// Logical offset (sum of previous payload lengths) of `data[0]`.
    pub offset: u64,
    pub data: Vec<u8>,
}

impl Frame {
    /// Drop the part of this frame before logical offset `from`.
    pub fn from_offset(mut self, from: u64) -> Option<Frame> {
        let end = self.offset + self.data.len() as u64;
        if end <= from {
            return None;
        }
        if self.offset < from {
            self.data.drain(..(from - self.offset) as usize);
            self.offset = from;
        }
        Some(self)
    }

    pub fn end(&self) -> u64 {
        self.offset + self.data.len() as u64
    }
}

/// Incremental decoder: feed it bytes as the file grows.
#[derive(Debug, Default)]
pub struct FrameReader {
    pending: Vec<u8>,
    logical: u64,
}

impl FrameReader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn logical_offset(&self) -> u64 {
        self.logical
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Frame> {
        self.pending.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut pos = 0;
        while self.pending.len() - pos >= HEADER {
            let h = &self.pending[pos..pos + HEADER];
            let len = u32::from_le_bytes(h[9..13].try_into().expect("4 bytes")) as usize;
            if self.pending.len() - pos < HEADER + len {
                break;
            }
            let ts_us = u64::from_le_bytes(h[1..9].try_into().expect("8 bytes"));
            let data = self.pending[pos + HEADER..pos + HEADER + len].to_vec();
            out.push(Frame {
                stream: Stream::from_u8(h[0]),
                ts_us,
                offset: self.logical,
                data,
            });
            self.logical += len as u64;
            pos += HEADER + len;
        }
        self.pending.drain(..pos);
        out
    }
}

#[cfg(test)]
#[path = "spec_tests.rs"]
mod tests;

/// Longest socket path we use directly (sockaddr_un is 104 bytes on macOS).
const MAX_SOCK_PATH: usize = 100;

/// Control socket location for a run dir. Normally `<run-dir>/control.sock`;
/// when that exceeds the OS limit for Unix socket paths, a short,
/// deterministic path in the temp dir derived from the run dir.
pub fn socket_path(run_dir: &std::path::Path) -> PathBuf {
    let direct = run_dir.join(SOCK);
    if direct.as_os_str().len() <= MAX_SOCK_PATH {
        return direct;
    }
    let hash = crate::hash::hex64(crate::hash::fnv1a64(run_dir.as_os_str().as_encoded_bytes()));
    let tmp = std::env::temp_dir().join(format!("cue-{hash}.sock"));
    if tmp.as_os_str().len() <= MAX_SOCK_PATH {
        tmp
    } else {
        PathBuf::from(format!("/tmp/cue-{hash}.sock"))
    }
}

/// Environment variables passed through from Cue to supervisors and scripts.
/// Everything else Cue was started with (secrets in particular) stays out;
/// scripts get this, the `RUN_*` / `CUE_*` variables and their own `env`.
pub const INHERITED_ENV: [&str; 9] = [
    "PATH", "HOME", "USER", "LOGNAME", "SHELL", "LANG", "LANGUAGE", "TZ", "TMPDIR",
];

/// The current process's values for [`INHERITED_ENV`] and `LC_*`.
pub fn inherited_env() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    std::env::vars_os()
        .filter(|(k, _)| {
            k.to_str()
                .is_some_and(|k| INHERITED_ENV.contains(&k) || k.starts_with("LC_"))
        })
        .collect()
}
