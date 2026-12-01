//! The supervisor owns exactly one run's process group and writes its run
//! dir (DESIGN §4.1–§4.2). It never touches the database and is fully
//! synchronous (threads + channels), so it has no async runtime to fail.
//!
//! Lifecycle: read and delete the private spec → bind `control.sock` →
//! spawn the script in a new process group → stream masked output into
//! `output.frames` / `output.log` → enforce timeout / stop / kill / output
//! cap → kill leftover group members → write `exit.json` atomically.

mod mask;
mod owner;

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use cue_core::run::RunState;
use cue_core::spec::{self, Control, ExitInfo, Stream, SupervisorSpec};
use rustix::process::{Pid, Signal};

pub use mask::Masker;

pub struct Options {
    /// Detach from the parent's session (`setsid`). True for real runs,
    /// false when tests drive the supervisor in-process.
    pub detach: bool,
}

enum Event {
    Out(Stream, Vec<u8>),
    Eof,
    Exited(std::io::Result<ExitStatus>),
    Ctl(Control, Sender<String>),
}

#[derive(Clone, Copy, PartialEq)]
enum Ending {
    None,
    Stop,
    Kill,
    Timeout,
    /// The artifacts dir grew past `max_artifacts`.
    Artifacts,
}

/// How often the artifacts dir is measured against `max_artifacts`.
const ARTIFACT_CHECK: Duration = Duration::from_secs(1);

const PRIV_HINT: &str = "Cue must run as root to use os_user";

fn now_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

struct Output {
    frames: File,
    log: File,
    written: u64,
    max: Option<u64>,
    truncated: bool,
}

impl Output {
    fn open(dir: &Path, max: Option<u64>) -> std::io::Result<Self> {
        let open = |name| {
            OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(dir.join(name))
        };
        Ok(Self {
            frames: open(spec::FRAMES)?,
            log: open(spec::LOG)?,
            written: 0,
            max,
            truncated: false,
        })
    }

    fn system(&mut self, msg: &str) {
        let line = format!("[cue] {msg}\n");
        let _ = spec::write_frame(&mut self.frames, Stream::System, now_us(), line.as_bytes());
        let _ = self.log.write_all(line.as_bytes());
    }

    fn write(&mut self, stream: Stream, mut data: &[u8]) {
        if data.is_empty() || self.truncated {
            return;
        }
        if let Some(max) = self.max {
            let room = max.saturating_sub(self.written) as usize;
            if data.len() > room {
                data = &data[..room];
                self.truncated = true;
            }
        }
        if !data.is_empty() {
            let _ = spec::write_frame(&mut self.frames, stream, now_us(), data);
            let _ = self.log.write_all(data);
            self.written += data.len() as u64;
        }
        if self.truncated {
            self.system(&format!(
                "output truncated at {} bytes (max_output)",
                self.written
            ));
        }
    }
}

/// Entry point for `cue supervise <run-dir>`. If the supervisor cannot even
/// start the script (bad spec, socket bind failure, ...), it still records a
/// `failed` exit.json with the reason so the failure is never silent.
pub fn run(run_dir: &Path, opts: Options) -> Result<ExitInfo, String> {
    let result = run_inner(run_dir, opts);
    if let Err(e) = &result
        && !run_dir.join(spec::EXIT).exists()
    {
        let now = cue_core::now_ms();
        if let Ok(mut out) = Output::open(run_dir, None) {
            out.system(&format!("supervisor failed: {e}"));
        }
        let info = ExitInfo {
            state: RunState::Failed,
            exit_code: None,
            signal: None,
            started_at: now,
            ended_at: now,
            truncated: false,
            error: Some(format!("supervisor failed: {e}")),
        };
        let _ = write_atomic(
            &run_dir.join(spec::EXIT),
            &serde_json::to_vec_pretty(&info).unwrap_or_default(),
        );
    }
    result
}

fn run_inner(run_dir: &Path, opts: Options) -> Result<ExitInfo, String> {
    if opts.detach {
        // New session: no controlling terminal, not killed with the server.
        rustix::process::setsid().map_err(|e| format!("setsid: {e}"))?;
    }
    fs::write(run_dir.join(spec::PID), std::process::id().to_string())
        .map_err(|e| format!("pid file: {e}"))?;

    let spec_path = run_dir.join(spec::SPEC);
    let spec: SupervisorSpec =
        serde_json::from_slice(&fs::read(&spec_path).map_err(|e| format!("read spec: {e}"))?)
            .map_err(|e| format!("parse spec: {e}"))?;
    let _ = fs::remove_file(&spec_path);

    let mut out =
        Output::open(run_dir, spec.max_output).map_err(|e| format!("open output: {e}"))?;
    let started_at = cue_core::now_ms();
    let (tx, rx) = mpsc::channel::<Event>();

    // Control socket (non-blocking accept loop so it can be shut down).
    let sock_path = spec::socket_path(run_dir);
    let _ = fs::remove_file(&sock_path);
    let listener =
        UnixListener::bind(&sock_path).map_err(|e| format!("bind control socket: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let ctl_thread = {
        let (tx, shutdown) = (tx.clone(), shutdown.clone());
        std::thread::spawn(move || control_loop(listener, tx, shutdown))
    };

    let finish = |info: ExitInfo, shutdown: &AtomicBool| -> Result<ExitInfo, String> {
        // exit.json first: the server treats "no exit.json and no live
        // supervisor" as lost, so the commit point must precede cleanup.
        let _ = fs::remove_file(run_dir.join(spec::PARAMS));
        write_atomic(
            &run_dir.join(spec::EXIT),
            &serde_json::to_vec_pretty(&info).map_err(|e| e.to_string())?,
        )?;
        shutdown.store(true, Ordering::SeqCst);
        let _ = fs::remove_file(&sock_path);
        Ok(info)
    };

    // Interactive runs get a PTY; the script's stdio is its slave side.
    let pty = match spec.pty {
        Some(size) => Some(open_pty(size).map_err(|e| format!("open pty: {e}"))?),
        None => None,
    };
    // With `pty_exec`, a helper makes the PTY the script's controlling
    // terminal (setsid + TIOCSCTTY) and then execs it; it becomes its own
    // session and process group, so no process_group(0) here.
    let (program, args): (&String, Vec<&String>) = match (&pty, spec.pty_exec.split_first()) {
        (Some(_), Some((helper, rest))) => (helper, rest.iter().chain(&spec.argv).collect()),
        _ => (&spec.argv[0], spec.argv[1..].iter().collect()),
    };
    // `os_user`: give the script its files, then switch to it at exec.
    let switch = spec.os_user.as_ref().filter(|a| owner::needs_switch(a));
    let handed = match switch {
        Some(a) => owner::hand_over(run_dir, a).map_err(|e| {
            format!(
                "os_user {:?}: cannot hand the run's files over ({e}); {}",
                a.name, PRIV_HINT
            )
        }),
        None => Ok(()),
    };
    let mut cmd = Command::new(program);
    cmd.args(args).env_clear().envs(spec::inherited_env());
    if let Some(a) = &spec.os_user {
        cmd.env("HOME", &a.home)
            .env("USER", &a.name)
            .env("LOGNAME", &a.name);
        if !a.shell.is_empty() {
            cmd.env("SHELL", &a.shell);
        }
    }
    cmd.envs(&spec.env);
    if let Some(a) = switch {
        // std drops supplementary groups when switching from root.
        cmd.uid(a.uid).gid(a.gid);
    }
    match &pty {
        Some((_, slave)) => {
            let io = |f: &File| f.try_clone().map(Stdio::from);
            cmd.stdin(io(slave).map_err(|e| e.to_string())?)
                .stdout(io(slave).map_err(|e| e.to_string())?)
                .stderr(io(slave).map_err(|e| e.to_string())?)
                .env("TERM", "xterm-256color");
            if spec.pty_exec.is_empty() {
                cmd.process_group(0);
            }
        }
        None => {
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0);
        }
    }
    if let Some(cwd) = &spec.cwd {
        cmd.current_dir(cwd);
    }
    if let (Some(a), Some((_, slave))) = (switch, &pty) {
        // So the script can reopen its terminal by name (tty, ssh, sudo).
        let _ = rustix::fs::fchown(
            slave,
            Some(rustix::fs::Uid::from_raw(a.uid)),
            Some(rustix::fs::Gid::from_raw(a.gid)),
        );
    }
    let spawned = handed.and_then(|()| {
        cmd.spawn().map_err(|e| {
            let hint = match switch {
                Some(a) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    format!(" (switching to os_user {:?}: {PRIV_HINT})", a.name)
                }
                _ => String::new(),
            };
            format!("failed to start {:?}: {e}{hint}", spec.argv[0])
        })
    });
    // Close our copies of the slave side, or the master never sees EOF.
    drop(cmd);
    let master = pty.map(|(m, _slave)| m);
    let mut child = match spawned {
        Ok(c) => c,
        Err(msg) => {
            if let Some(a) = switch {
                owner::take_back(run_dir, a);
            }
            out.system(&msg);
            let info = ExitInfo {
                state: RunState::Failed,
                exit_code: None,
                signal: None,
                started_at,
                ended_at: cue_core::now_ms(),
                truncated: false,
                error: Some(msg),
            };
            let r = finish(info, &shutdown);
            let _ = ctl_thread.join();
            return r;
        }
    };
    let pgid = Pid::from_raw(child.id() as i32).ok_or("invalid child pid")?;

    let readers: Vec<(Stream, Option<Box<dyn Read + Send>>)> = match &master {
        // Reading the master returns EIO once every slave fd is closed: EOF.
        Some(m) => vec![(
            Stream::Pty,
            Some(Box::new(m.try_clone().map_err(|e| e.to_string())?) as Box<dyn Read + Send>),
        )],
        None => vec![
            (
                Stream::Stdout,
                child
                    .stdout
                    .take()
                    .map(|p| Box::new(p) as Box<dyn Read + Send>),
            ),
            (
                Stream::Stderr,
                child
                    .stderr
                    .take()
                    .map(|p| Box::new(p) as Box<dyn Read + Send>),
            ),
        ],
    };
    let expected_eofs = readers.len();
    for (stream, pipe) in readers {
        let (tx, mut pipe) = (tx.clone(), pipe.expect("piped"));
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(Event::Out(stream, buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = tx.send(Event::Eof);
        });
    }
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Event::Exited(child.wait()));
        });
    }
    drop(tx);

    let mut maskers = [Masker::new(&spec.mask), Masker::new(&spec.mask)];
    let midx = |s: Stream| usize::from(s == Stream::Stderr);
    let timeout_at = spec
        .timeout_ms
        .map(|ms| Instant::now() + Duration::from_millis(ms));
    let grace = Duration::from_millis(spec.stop_grace_ms);
    let mut ending = Ending::None;
    let mut kill_at: Option<Instant> = None;
    let mut status: Option<std::io::Result<ExitStatus>> = None;
    let mut eofs = 0;
    let mut drain_deadline: Option<Instant> = None;
    let artifacts_dir = run_dir.join(spec::ARTIFACTS);
    let mut next_artifact_check = Instant::now() + ARTIFACT_CHECK;

    let signal = |sig: Signal| {
        let _ = rustix::process::kill_process_group(pgid, sig);
    };

    loop {
        if status.is_some()
            && (eofs == expected_eofs || drain_deadline.is_some_and(|d| Instant::now() >= d))
        {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(Event::Out(stream, data)) => {
                let masked = maskers[midx(stream)].feed(&data);
                out.write(stream, &masked);
            }
            Ok(Event::Eof) => eofs += 1,
            Ok(Event::Exited(s)) => {
                status = Some(s);
                // The main process is gone; anything left in its group is a
                // leftover background job. Kill it so pipes close (DESIGN §18).
                signal(Signal::KILL);
                drain_deadline = Some(Instant::now() + Duration::from_secs(2));
            }
            Ok(Event::Ctl(cmd, reply)) => {
                let mut refused: Option<String> = None;
                match cmd {
                    Control::Status => {}
                    Control::Input { data } => match &master {
                        Some(m) => {
                            let mut w: &File = m;
                            if let Err(e) = w.write_all(data.as_bytes()) {
                                refused = Some(format!("write to terminal: {e}"));
                            }
                        }
                        None => refused = Some("not interactive".into()),
                    },
                    Control::Resize { cols, rows } => match &master {
                        Some(m) => {
                            let size = rustix::termios::Winsize {
                                ws_row: rows.clamp(1, 1000),
                                ws_col: cols.clamp(1, 1000),
                                ws_xpixel: 0,
                                ws_ypixel: 0,
                            };
                            let _ = rustix::termios::tcsetwinsize(m, size);
                            // With a controlling terminal the kernel sends
                            // SIGWINCH itself; without one, do it for it.
                            if spec.pty_exec.is_empty() {
                                signal(Signal::WINCH);
                            }
                        }
                        None => refused = Some("not interactive".into()),
                    },
                    Control::Stop if ending == Ending::None => {
                        ending = Ending::Stop;
                        out.system("stop requested; sending SIGTERM");
                        signal(Signal::TERM);
                        kill_at = Some(Instant::now() + grace);
                    }
                    Control::Kill if ending != Ending::Kill => {
                        ending = Ending::Kill;
                        out.system("kill requested; sending SIGKILL");
                        signal(Signal::KILL);
                    }
                    _ => {}
                }
                let state = if status.is_some() {
                    "finishing"
                } else {
                    "running"
                };
                let _ = reply.send(match refused {
                    Some(why) => format!(
                        "{{\"ok\":false,\"error\":{}}}\n",
                        serde_json::Value::String(why)
                    ),
                    None => format!("{{\"ok\":true,\"state\":\"{state}\"}}\n"),
                });
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if status.is_none() {
            if ending == Ending::None && timeout_at.is_some_and(|t| Instant::now() >= t) {
                ending = Ending::Timeout;
                out.system(&format!(
                    "timed out after {}ms; sending SIGTERM",
                    spec.timeout_ms.unwrap_or(0)
                ));
                signal(Signal::TERM);
                kill_at = Some(Instant::now() + grace);
            }
            if let Some(max) = spec.max_artifacts
                && ending != Ending::Artifacts
                && Instant::now() >= next_artifact_check
            {
                next_artifact_check = Instant::now() + ARTIFACT_CHECK;
                let size = owner::dir_size(&artifacts_dir);
                if size > max {
                    ending = Ending::Artifacts;
                    out.system(&format!(
                        "artifacts reached {size} bytes, over max_artifacts ({max}); killing the run"
                    ));
                    signal(Signal::KILL);
                }
            }
            if kill_at.is_some_and(|t| Instant::now() >= t) {
                out.system("grace period elapsed; sending SIGKILL");
                signal(Signal::KILL);
                kill_at = None;
            }
        }
    }

    let flushed: &[Stream] = if master.is_some() {
        &[Stream::Pty]
    } else {
        &[Stream::Stdout, Stream::Stderr]
    };
    for (i, stream) in flushed.iter().enumerate() {
        let rest = maskers[i].flush();
        out.write(*stream, &rest);
    }

    // A last check catches a script that wrote too much between checks and
    // exited. Oversized artifacts are deleted: the limit protects the disk.
    let mut artifacts_error = None;
    if let Some(max) = spec.max_artifacts {
        let size = owner::dir_size(&artifacts_dir);
        if ending == Ending::Artifacts || size > max {
            if ending == Ending::None {
                ending = Ending::Artifacts;
            }
            let deleted = match owner::clear_dir(&artifacts_dir) {
                Ok(()) => "deleted them",
                Err(_) => "could not delete them",
            };
            let msg = format!("artifacts exceeded max_artifacts ({max} bytes); {deleted}");
            out.system(&msg);
            artifacts_error = Some(msg);
        }
    }
    if let Some(a) = switch {
        for e in owner::take_back(run_dir, a) {
            out.system(&format!("taking files back from os_user {:?}: {e}", a.name));
        }
    }

    let (exit_code, sig, error) = match status {
        Some(Ok(s)) => (s.code(), s.signal(), None),
        Some(Err(e)) => (None, None, Some(format!("wait failed: {e}"))),
        None => (
            None,
            None,
            Some("supervisor lost track of the process".into()),
        ),
    };
    let state = match ending {
        Ending::Timeout => RunState::TimedOut,
        Ending::Kill => RunState::Killed,
        Ending::Stop => RunState::Stopped,
        Ending::Artifacts => RunState::Failed,
        Ending::None if exit_code == Some(0) => RunState::Succeeded,
        Ending::None => RunState::Failed,
    };
    let info = ExitInfo {
        state,
        exit_code,
        signal: sig,
        started_at,
        ended_at: cue_core::now_ms(),
        truncated: out.truncated,
        error: artifacts_error.or(error),
    };
    let r = finish(info, &shutdown);
    let _ = ctl_thread.join();
    r
}

fn control_loop(listener: UnixListener, tx: Sender<Event>, shutdown: Arc<AtomicBool>) {
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let tx = tx.clone();
                std::thread::spawn(move || handle_conn(stream, tx));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn handle_conn(stream: UnixStream, tx: Sender<Event>) {
    let _ = stream.set_nonblocking(false);
    // No read timeout: terminal sessions keep one connection open while idle.
    let _ = stream.set_read_timeout(None);
    let mut w = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        let reply = match serde_json::from_str::<Control>(&line) {
            Ok(cmd) => {
                let (rtx, rrx) = mpsc::channel();
                if tx.send(Event::Ctl(cmd, rtx)).is_err() {
                    "{\"ok\":false,\"error\":\"finished\"}\n".to_string()
                } else {
                    rrx.recv_timeout(Duration::from_secs(5))
                        .unwrap_or_else(|_| "{\"ok\":false}\n".into())
                }
            }
            Err(e) => format!("{{\"ok\":false,\"error\":{:?}}}\n", e.to_string()),
        };
        if w.write_all(reply.as_bytes()).is_err() {
            break;
        }
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    f.write_all(bytes)
        .and_then(|_| f.sync_all())
        .map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// A new PTY pair of the given size: (master, slave). The slave is opened
/// with O_NOCTTY so it never becomes the supervisor's own terminal.
fn open_pty(size: spec::PtySize) -> std::io::Result<(File, File)> {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?;
    grantpt(&master)?;
    unlockpt(&master)?;
    rustix::termios::tcsetwinsize(
        &master,
        rustix::termios::Winsize {
            ws_row: size.rows.clamp(1, 1000),
            ws_col: size.cols.clamp(1, 1000),
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )?;
    let name = ptsname(&master, Vec::new())?;
    let slave = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(rustix::fs::OFlags::NOCTTY.bits() as i32)
        .open(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(name.as_bytes()))?;
    Ok((File::from(master), slave))
}
