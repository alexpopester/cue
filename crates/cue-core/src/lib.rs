//! Core domain model for Cue: script definitions, parameters, templates and runs.
//!
//! This crate does no network or process I/O; it only reads config files.
//! See `docs/DESIGN.md` §5–§7.

pub mod access;
pub mod account;
pub mod config;
pub mod cron;
pub mod glob;
pub mod hash;
pub mod ids;
pub mod params;
pub mod result;
pub mod run;
pub mod spec;
pub mod template;
pub mod tz;
pub mod units;

/// Version of the server↔runner protocol (DESIGN §4.3). Bump on breaking changes.
pub const RUNNER_PROTOCOL_VERSION: u32 = 1;

/// Current unix time in milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
