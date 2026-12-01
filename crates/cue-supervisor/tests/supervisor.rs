//! Integration tests: real processes through the supervisor (DESIGN §4.2).

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cue_core::run::RunState;
use cue_core::spec::{self, ExitInfo, FrameReader, Stream, SupervisorSpec};
use cue_supervisor::{Options, run};

struct RunDir(PathBuf);
impl Drop for RunDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn spec_for(script: &str) -> SupervisorSpec {
    SupervisorSpec {
        argv: vec!["sh".into(), "-c".into(), script.into()],
        env: BTreeMap::new(),
        cwd: None,
        timeout_ms: None,
        stop_grace_ms: 2_000,
        max_output: None,
        mask: vec![],
        pty: None,
        pty_exec: vec![],
        max_artifacts: None,
        os_user: None,
    }
}

fn prepare(spec: &SupervisorSpec) -> RunDir {
    let dir = std::env::temp_dir().join(format!("cue-sup-{}", cue_core::ids::RunId::new()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(spec::SPEC), serde_json::to_vec(spec).unwrap()).unwrap();
    RunDir(dir)
}

fn supervise(spec: SupervisorSpec) -> (RunDir, ExitInfo) {
    let dir = prepare(&spec);
    let info = run(&dir.0, Options { detach: false }).unwrap();
    (dir, info)
}

fn output(dir: &Path) -> Vec<(Stream, String)> {
    let bytes = std::fs::read(dir.join(spec::FRAMES)).unwrap_or_default();
    FrameReader::new()
        .feed(&bytes)
        .into_iter()
        .map(|f| (f.stream, String::from_utf8_lossy(&f.data).into_owned()))
        .collect()
}

fn text(dir: &Path, stream: Stream) -> String {
    output(dir)
        .into_iter()
        .filter(|(s, _)| *s == stream)
        .map(|(_, t)| t)
        .collect()
}

fn control(dir: &Path, cmd: &str) -> String {
    control_raw(dir, &format!("{{\"cmd\":\"{cmd}\"}}"))
}

/// Send one JSON control line verbatim.
fn control_raw(dir: &Path, json: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut s = loop {
        match UnixStream::connect(dir.join(spec::SOCK)) {
            Ok(s) => break s,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => panic!("control socket never appeared: {e}"),
        }
    };
    writeln!(s, "{json}").unwrap();
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).unwrap();
    line
}

fn spawn_supervisor(spec: SupervisorSpec) -> (RunDir, std::thread::JoinHandle<ExitInfo>) {
    let dir = prepare(&spec);
    let path = dir.0.clone();
    let h = std::thread::spawn(move || run(&path, Options { detach: false }).unwrap());
    (dir, h)
}

#[test]
fn successful_run_captures_both_streams_and_writes_exit() {
    let (dir, info) = supervise(spec_for("echo out; echo err >&2"));
    assert_eq!(info.state, RunState::Succeeded);
    assert_eq!(info.exit_code, Some(0));
    assert_eq!(text(&dir.0, Stream::Stdout), "out\n");
    assert_eq!(text(&dir.0, Stream::Stderr), "err\n");
    let log = std::fs::read_to_string(dir.0.join(spec::LOG)).unwrap();
    assert!(log.contains("out\n") && log.contains("err\n"));
    let on_disk: ExitInfo =
        serde_json::from_slice(&std::fs::read(dir.0.join(spec::EXIT)).unwrap()).unwrap();
    assert_eq!(on_disk, info);
    assert!(
        !dir.0.join(spec::SPEC).exists(),
        "private spec must be deleted"
    );
    assert!(!dir.0.join(spec::SOCK).exists(), "socket removed at exit");
    assert!(info.ended_at >= info.started_at);
}

#[test]
fn non_zero_exit_is_failed() {
    let (_dir, info) = supervise(spec_for("exit 3"));
    assert_eq!(info.state, RunState::Failed);
    assert_eq!(info.exit_code, Some(3));
}

#[test]
fn unstartable_command_is_failed_with_reason() {
    let mut s = spec_for("");
    s.argv = vec!["/definitely/not/a/binary".into()];
    let (dir, info) = supervise(s);
    assert_eq!(info.state, RunState::Failed);
    assert!(
        info.error
            .as_deref()
            .unwrap()
            .contains("/definitely/not/a/binary")
    );
    assert!(text(&dir.0, Stream::System).contains("failed to start"));
}

#[test]
fn env_and_cwd_are_applied() {
    let mut s = spec_for("echo \"$GREETING from $(pwd)\"");
    s.env.insert("GREETING".into(), "hi".into());
    s.cwd = Some("/".into());
    let (dir, _) = supervise(s);
    assert_eq!(text(&dir.0, Stream::Stdout), "hi from /\n");
}

#[test]
fn secrets_are_masked_before_reaching_disk_even_when_split() {
    let mut s = spec_for("printf 'token=hun'; sleep 0.1; printf 'ter2\\n'; echo hunter2 >&2");
    s.mask = vec!["hunter2".into()];
    let (dir, _) = supervise(s);
    assert_eq!(text(&dir.0, Stream::Stdout), "token=••••\n");
    assert_eq!(text(&dir.0, Stream::Stderr), "••••\n");
    let raw = std::fs::read(dir.0.join(spec::FRAMES)).unwrap();
    let log = std::fs::read(dir.0.join(spec::LOG)).unwrap();
    for hay in [raw, log] {
        assert!(
            !hay.windows(7).any(|w| w == b"hunter2"),
            "secret leaked to disk"
        );
    }
}

#[test]
fn timeout_stops_the_run() {
    let mut s = spec_for("echo start; sleep 30");
    s.timeout_ms = Some(300);
    let t = Instant::now();
    let (dir, info) = supervise(s);
    assert_eq!(info.state, RunState::TimedOut);
    assert!(t.elapsed() < Duration::from_secs(5));
    assert!(text(&dir.0, Stream::System).contains("timed out"));
}

#[test]
fn stop_via_control_socket() {
    let (dir, h) = spawn_supervisor(spec_for("echo ready; sleep 30"));
    let status = control(&dir.0, "status");
    assert!(status.contains("\"running\""), "{status}");
    control(&dir.0, "stop");
    let info = h.join().unwrap();
    assert_eq!(info.state, RunState::Stopped);
    assert_eq!(info.signal, Some(15));
}

#[test]
fn stop_escalates_to_kill_after_grace() {
    let mut s = spec_for("trap '' TERM; echo ready; sleep 30");
    s.stop_grace_ms = 300;
    let (dir, h) = spawn_supervisor(s);
    // wait until the trap is installed
    let deadline = Instant::now() + Duration::from_secs(5);
    while !text(&dir.0, Stream::Stdout).contains("ready") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let t = Instant::now();
    control(&dir.0, "stop");
    let info = h.join().unwrap();
    assert_eq!(info.state, RunState::Stopped);
    assert_eq!(info.signal, Some(9));
    assert!(t.elapsed() >= Duration::from_millis(250));
}

#[test]
fn kill_is_immediate() {
    let (dir, h) = spawn_supervisor(spec_for("trap '' TERM; sleep 30"));
    control(&dir.0, "kill");
    let info = h.join().unwrap();
    assert_eq!(info.state, RunState::Killed);
}

#[test]
fn leftover_background_processes_are_cleaned_up() {
    let pidfile = std::env::temp_dir().join(format!("cue-bg-{}", cue_core::ids::RunId::new()));
    let (_dir, info) = supervise(spec_for(&format!(
        "sleep 30 & echo $! > {}; exit 0",
        pidfile.display()
    )));
    assert_eq!(info.state, RunState::Succeeded);
    let pid: i32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let _ = std::fs::remove_file(&pidfile);
    std::thread::sleep(Duration::from_millis(100));
    let alive =
        rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap()).is_ok();
    assert!(!alive, "background child {pid} survived its run");
}

#[test]
fn output_is_capped_but_the_run_continues() {
    let mut s = spec_for("head -c 100000 /dev/zero | tr '\\0' x; echo; echo done >&2");
    s.max_output = Some(1000);
    let (dir, info) = supervise(s);
    assert_eq!(info.state, RunState::Succeeded);
    assert!(info.truncated);
    let payload: usize = output(&dir.0)
        .iter()
        .filter(|(s, _)| *s != Stream::System)
        .map(|(_, t)| t.len())
        .sum();
    assert!(payload <= 1000, "{payload}");
    assert!(text(&dir.0, Stream::System).contains("truncated"));
}

#[test]
fn long_run_dir_paths_still_get_a_working_control_socket() {
    // Unix socket paths are limited to ~104-108 bytes; deep data dirs exceed it.
    let deep = std::env::temp_dir()
        .join(format!("cue-long-{}", cue_core::ids::RunId::new()))
        .join("a-very-long-directory-name-to-push-the-path-length-well-beyond-the-limit")
        .join(cue_core::ids::RunId::new().to_string());
    std::fs::create_dir_all(&deep).unwrap();
    let s = spec_for("echo ready; sleep 30");
    std::fs::write(deep.join(spec::SPEC), serde_json::to_vec(&s).unwrap()).unwrap();
    assert!(deep.join(spec::SOCK).as_os_str().len() > 108);
    let path = deep.clone();
    let h = std::thread::spawn(move || run(&path, Options { detach: false }).unwrap());
    let sock = spec::socket_path(&deep);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sock.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut c = UnixStream::connect(&sock).expect("fallback socket reachable");
    writeln!(c, "{{\"cmd\":\"stop\"}}").unwrap();
    assert_eq!(h.join().unwrap().state, RunState::Stopped);
    assert!(!sock.exists(), "fallback socket cleaned up");
    let _ = std::fs::remove_dir_all(deep.parent().unwrap().parent().unwrap());
}

#[test]
fn startup_failures_are_recorded_not_silent() {
    let dir = std::env::temp_dir().join(format!("cue-sup-{}", cue_core::ids::RunId::new()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(spec::SPEC), b"{ not json").unwrap();
    assert!(run(&dir, Options { detach: false }).is_err());
    let exit: ExitInfo =
        serde_json::from_slice(&std::fs::read(dir.join(spec::EXIT)).unwrap()).unwrap();
    assert_eq!(exit.state, RunState::Failed);
    assert!(exit.error.unwrap().contains("parse spec"));
    let _ = std::fs::remove_dir_all(&dir);
}

// --- interactive (PTY) -----------------------------------------------------------

fn pty_spec(script: &str) -> SupervisorSpec {
    SupervisorSpec {
        pty: Some(spec::PtySize {
            cols: 100,
            rows: 30,
        }),
        ..spec_for(script)
    }
}

/// Run in the background so the test can talk to the control socket.
fn supervise_bg(spec: SupervisorSpec) -> (RunDir, std::thread::JoinHandle<ExitInfo>) {
    let dir = prepare(&spec);
    let path = dir.0.clone();
    let h = std::thread::spawn(move || run(&path, Options { detach: false }).unwrap());
    (dir, h)
}

fn wait_for_output(dir: &Path, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !text(dir, Stream::Pty).contains(needle) {
        assert!(
            Instant::now() < deadline,
            "never saw {needle:?}; got {:?}",
            text(dir, Stream::Pty)
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn pty_runs_see_a_terminal_of_the_requested_size() {
    let (dir, info) = supervise(pty_spec("[ -t 0 ] && [ -t 1 ] && echo is-a-tty; stty size"));
    assert_eq!(info.state, RunState::Succeeded, "{:?}", output(&dir.0));
    let out = text(&dir.0, Stream::Pty);
    assert!(out.contains("is-a-tty"), "{out:?}");
    assert!(out.contains("30 100"), "{out:?}");
    assert!(
        text(&dir.0, Stream::Stdout).is_empty(),
        "PTY output is its own stream"
    );
}

#[test]
fn pty_input_and_resize() {
    let (dir, h) = supervise_bg(pty_spec(
        "printf 'name? '; read name; echo \"hello, $name\"; read _; stty size",
    ));
    wait_for_output(&dir.0, "name? ");
    let r = control_raw(&dir.0, r#"{"cmd":"input","data":"cue\n"}"#);
    assert!(r.contains("\"ok\":true"), "{r}");
    wait_for_output(&dir.0, "hello, cue");
    assert!(
        control_raw(&dir.0, r#"{"cmd":"resize","cols":120,"rows":40}"#).contains("\"ok\":true")
    );
    control_raw(&dir.0, r#"{"cmd":"input","data":"\n"}"#);
    let info = h.join().unwrap();
    assert_eq!(info.state, RunState::Succeeded);
    assert!(
        text(&dir.0, Stream::Pty).contains("40 120"),
        "{:?}",
        text(&dir.0, Stream::Pty)
    );
}

#[test]
fn input_is_refused_without_a_pty() {
    let (dir, h) = supervise_bg(spec_for("sleep 1"));
    let r = control_raw(&dir.0, r#"{"cmd":"input","data":"x"}"#);
    assert!(
        r.contains("\"ok\":false") && r.contains("not interactive"),
        "{r}"
    );
    h.join().unwrap();
}

#[test]
fn scripts_get_a_clean_environment() {
    // Whatever Cue itself was started with (secrets in particular) must not
    // leak into scripts: only a short allowlist plus the script's own env.
    assert!(
        std::env::var_os("CARGO_MANIFEST_DIR").is_some(),
        "cargo sets this for tests"
    );
    let mut spec = spec_for("env");
    spec.env.insert("MINE".into(), "yes".into());
    let (dir, exit) = supervise(spec);
    assert_eq!(exit.exit_code, Some(0));
    let out = text(&dir.0, Stream::Stdout);
    assert!(out.contains("MINE=yes"), "{out}");
    assert!(out.lines().any(|l| l.starts_with("PATH=")), "{out}");
    assert!(
        !out.contains("CARGO_MANIFEST_DIR"),
        "inherited env leaked: {out}"
    );
}

fn with_artifacts(spec: &SupervisorSpec) -> RunDir {
    let dir = prepare(spec);
    std::fs::create_dir_all(dir.0.join(spec::ARTIFACTS)).unwrap();
    dir
}

#[test]
fn artifacts_over_the_limit_kill_the_run_and_are_deleted() {
    let mut spec =
        spec_for("head -c 5000 /dev/zero > \"$ART/big\"; echo wrote; sleep 30; echo never");
    spec.max_artifacts = Some(1000);
    let dir = with_artifacts(&spec);
    let art = dir.0.join(spec::ARTIFACTS);
    // The script finds its artifacts dir through the env, like RUN_ARTIFACTS_DIR.
    spec.env
        .insert("ART".into(), art.to_string_lossy().into_owned());
    std::fs::write(dir.0.join(spec::SPEC), serde_json::to_vec(&spec).unwrap()).unwrap();

    let started = Instant::now();
    let exit = run(&dir.0, Options { detach: false }).unwrap();
    assert!(started.elapsed() < Duration::from_secs(10), "not killed");
    assert_eq!(exit.state, RunState::Failed);
    assert!(
        exit.error
            .as_deref()
            .unwrap_or("")
            .contains("max_artifacts"),
        "{exit:?}"
    );
    assert_eq!(std::fs::read_dir(&art).unwrap().count(), 0, "not deleted");
    let sys = text(&dir.0, Stream::System);
    assert!(sys.contains("over max_artifacts"), "{sys}");
    assert!(!text(&dir.0, Stream::Stdout).contains("never"));
}

#[test]
fn artifacts_written_just_before_exit_are_still_checked() {
    let mut spec = spec_for("head -c 5000 /dev/zero > \"$ART/big\"");
    spec.max_artifacts = Some(1000);
    let dir = with_artifacts(&spec);
    let art = dir.0.join(spec::ARTIFACTS);
    spec.env
        .insert("ART".into(), art.to_string_lossy().into_owned());
    std::fs::write(dir.0.join(spec::SPEC), serde_json::to_vec(&spec).unwrap()).unwrap();
    let exit = run(&dir.0, Options { detach: false }).unwrap();
    assert_eq!(exit.state, RunState::Failed, "{exit:?}");
    assert_eq!(std::fs::read_dir(&art).unwrap().count(), 0);

    // Under the limit: untouched.
    let mut spec = spec_for("head -c 500 /dev/zero > \"$ART/small\"");
    spec.max_artifacts = Some(1000);
    let dir = with_artifacts(&spec);
    let art = dir.0.join(spec::ARTIFACTS);
    spec.env
        .insert("ART".into(), art.to_string_lossy().into_owned());
    std::fs::write(dir.0.join(spec::SPEC), serde_json::to_vec(&spec).unwrap()).unwrap();
    let exit = run(&dir.0, Options { detach: false }).unwrap();
    assert_eq!(exit.state, RunState::Succeeded, "{exit:?}");
    assert!(art.join("small").exists());
}

fn me() -> (u32, u32) {
    (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    )
}

#[test]
fn os_user_sets_the_accounts_environment() {
    // Cue's own uid: no switch needed, but HOME/USER come from the account.
    let (uid, gid) = me();
    let mut spec = spec_for("echo \"$HOME|$USER|$LOGNAME|$SHELL\"; id -u");
    spec.os_user = Some(cue_core::account::Account {
        name: "scripts".into(),
        uid,
        gid,
        home: "/home/scripts".into(),
        shell: "/bin/sh".into(),
    });
    let (dir, exit) = supervise(spec);
    assert_eq!(exit.exit_code, Some(0), "{exit:?}");
    let out = text(&dir.0, Stream::Stdout);
    assert!(
        out.contains("/home/scripts|scripts|scripts|/bin/sh"),
        "{out}"
    );
    assert!(out.contains(&uid.to_string()), "{out}");
}

#[test]
fn os_user_without_privileges_fails_clearly() {
    let (uid, gid) = me();
    if uid == 0 {
        return; // root can switch; covered by the Docker test.
    }
    let mut spec = spec_for("echo should-not-run");
    spec.os_user = Some(cue_core::account::Account {
        name: "other".into(),
        uid: if uid == 65534 { 65533 } else { 65534 },
        gid,
        home: "/".into(),
        shell: String::new(),
    });
    let dir = with_artifacts(&spec);
    let exit = run(&dir.0, Options { detach: false }).unwrap();
    assert_eq!(exit.state, RunState::Failed);
    let err = exit.error.unwrap_or_default();
    assert!(
        err.contains("os_user \"other\"") && err.contains("root"),
        "{err}"
    );
    assert!(!text(&dir.0, Stream::Stdout).contains("should-not-run"));
}

#[test]
fn run_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, _) = supervise(spec_for("echo hi"));
    for f in [spec::FRAMES, spec::LOG, spec::EXIT] {
        let mode = std::fs::metadata(dir.0.join(f))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "{f} is {mode:o}");
    }
}
