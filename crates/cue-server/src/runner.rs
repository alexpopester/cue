//! In-process runner (DESIGN §4.3): queue, concurrency limits, supervisor
//! launch, the watch loop that turns run dirs into DB state, and stop/kill.
//!
//! All coordination goes through the run dir and SQLite, so the same code
//! path handles runs started by this process and runs adopted after a
//! restart.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use cue_core::config::{Loaded, OnLimit, Script};
use cue_core::ids::RunId;
use cue_core::run::RunState;
use cue_core::spec::{self, ExitInfo, RunMeta, SupervisorSpec};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, broadcast};

use crate::resolve::Launch;
use crate::store::{RunRow, Store};
use crate::{info, warn};

/// How long a launched run may go without a pid file before it is lost.
const PID_GRACE_MS: i64 = 15_000;

#[derive(Debug)]
pub enum SubmitError {
    LimitReached(String),
    /// Less than `min_free_space` left on the data disk.
    LowDisk(String),
    /// The script's `os_user` can't be resolved.
    OsUser(String),
    Io(String),
}

#[derive(Debug)]
pub enum StopError {
    NotFound,
    Conflict(String),
    Io(String),
}

pub struct Runner {
    pub store: Arc<Store>,
    pub runs_dir: PathBuf,
    /// `allowed_collect_roots` from server.toml (DESIGN §8.1).
    pub collect_roots: Vec<PathBuf>,
    pub supervisor_exe: PathBuf,
    pub max_concurrent: u32,
    /// `[runner] max_output` for scripts without their own (0: none).
    pub default_max_output: u64,
    /// `[runner] min_free_space` (0: no check).
    pub min_free_space: u64,
    /// `[runner] max_artifacts` for scripts without their own (0: none).
    pub default_max_artifacts: u64,
    /// `[runner] os_user` for scripts without their own.
    pub default_os_user: Option<String>,
    pub events: broadcast::Sender<RunRow>,
    pump_lock: Mutex<()>,
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)
}

/// The account a script runs as: its `os_user`, else `[runner] os_user`.
pub fn os_account(
    script: &Script,
    default: Option<&str>,
) -> Result<Option<cue_core::account::Account>, String> {
    script
        .os_user
        .as_deref()
        .or(default)
        .map(cue_core::account::lookup)
        .transpose()
}

/// Whether running as `a` means switching away from Cue's own user.
pub fn switches_user(a: &cue_core::account::Account) -> bool {
    (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    ) != (a.uid, a.gid)
}

/// Let other users pass through `dir` but not list or change it (group and
/// other: execute only). The data dir is otherwise private, so scripts
/// running as another user couldn't reach their own run dir.
fn allow_traverse(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::metadata(dir) else {
        return;
    };
    let mode = meta.permissions().mode() & 0o7777;
    let want = (mode & !0o066) | 0o011;
    if mode != want
        && let Err(e) = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(want))
    {
        warn!("cannot make {} traversable for os_user: {e}", dir.display());
    }
}

impl Runner {
    /// Free bytes on the disk holding the runs dir, and whether that is
    /// below `min_free_space`.
    pub fn disk(&self) -> Result<(u64, bool), String> {
        let s = rustix::fs::statvfs(&self.runs_dir).map_err(|e| e.to_string())?;
        let free = s.f_bavail.saturating_mul(s.f_frsize);
        Ok((free, self.min_free_space > 0 && free < self.min_free_space))
    }

    pub fn new(
        store: Arc<Store>,
        runs_dir: PathBuf,
        supervisor_exe: PathBuf,
        max_concurrent: u32,
    ) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            store,
            runs_dir,
            collect_roots: Vec::new(),
            supervisor_exe,
            max_concurrent,
            default_max_output: 0,
            min_free_space: 0,
            default_max_artifacts: 0,
            default_os_user: None,
            events,
            pump_lock: Mutex::new(()),
        }
    }

    /// Record a run that was never started (a schedule that couldn't fire),
    /// so it shows up in history with the reason (DESIGN §11.1).
    pub fn record_skipped(
        &self,
        script_id: &str,
        script_name: &str,
        user: &str,
        trigger: &str,
        params: serde_json::Value,
        reason: &str,
    ) -> Result<RunRow, String> {
        let id = RunId::new();
        let now = cue_core::now_ms();
        let row = RunRow {
            id,
            script_id: script_id.into(),
            script_name: script_name.into(),
            config_hash: String::new(),
            state: RunState::Skipped,
            trigger: trigger.into(),
            user: user.into(),
            concurrency_key: None,
            params,
            display_argv: Vec::new(),
            run_dir: self.runs_dir.join(id.to_string()),
            created_at: now,
            started_at: None,
            ended_at: Some(now),
            exit_code: None,
            signal: None,
            truncated: false,
            error: Some(reason.into()),
        };
        self.store.insert_run(&row).map_err(|e| e.to_string())?;
        self.emit(id);
        Ok(row)
    }

    /// Copy `collect` matches into the artifacts; problems go to `_cue_collect.log`.
    fn run_collect(&self, row: &RunRow) {
        let dir = self.runs_dir.join(row.id.to_string());
        let Ok(bytes) = std::fs::read(dir.join("collect.json")) else {
            return;
        };
        let patterns: Vec<String> = serde_json::from_slice(&bytes).unwrap_or_default();
        let dest = dir.join(spec::ARTIFACTS);
        let r = crate::collect::collect(&patterns, &self.collect_roots, &dest);
        if !r.errors.is_empty() {
            let _ = std::fs::write(dest.join("_cue_collect.log"), r.errors.join("\n") + "\n");
        }
    }

    /// Store the script's `$RUN_RESULT_JSON`, if it wrote one (DESIGN §8.2).
    /// The file lives in the run dir the server created, so the path is ours.
    fn ingest_result(&self, row: &RunRow) {
        use std::io::Read;
        let path = self.runs_dir.join(row.id.to_string()).join(spec::RESULT);
        let Ok(file) = std::fs::File::open(&path) else {
            return;
        };
        // Read one byte past the cap so oversize files are detected, not truncated.
        let mut bytes = Vec::new();
        let cap = cue_core::result::MAX_RESULT_BYTES as u64 + 1;
        if let Err(e) = file.take(cap).read_to_end(&mut bytes) {
            let _ = self
                .store
                .set_result(row.id, None, Some(&format!("cannot read result: {e}")));
            return;
        }
        // With `os_user` the supervisor creates the file empty for the script.
        if bytes.is_empty() {
            return;
        }
        let stored = match cue_core::result::parse_result(&bytes) {
            Ok(v) => self.store.set_result(row.id, Some(&v), None),
            Err(e) => self.store.set_result(row.id, None, Some(&e)),
        };
        if let Err(e) = stored {
            warn!("run {}: storing result: {e}", row.id);
        }
    }

    fn emit(&self, id: RunId) {
        if let Ok(Some(row)) = self.store.get_run(id) {
            let _ = self.events.send(row);
        }
    }

    fn active_count(&self, script_id: &str) -> usize {
        let count = |s| {
            self.store
                .runs_in_state(s)
                .unwrap_or_default()
                .iter()
                .filter(|r| r.script_id == script_id)
                .count()
        };
        count(RunState::Running) + count(RunState::Queued)
    }

    /// Create the run dir and DB row, then try to start it.
    pub async fn submit(
        &self,
        script: &Script,
        launch: Launch,
        user: &str,
        trigger: &str,
        loaded: &Loaded,
    ) -> Result<RunRow, SubmitError> {
        if script.on_limit == OnLimit::Reject
            && let Some(max) = script.max_concurrent
            && self.active_count(script.id.as_str()) >= max as usize
        {
            return Err(SubmitError::LimitReached(format!(
                "{} already has {max} active run(s) and on_limit = \"reject\"",
                script.id
            )));
        }

        if let Ok((free, true)) = self.disk() {
            return Err(SubmitError::LowDisk(format!(
                "only {} MB free on the data disk (min_free_space is {} MB); free some space or lower the limit",
                free >> 20,
                self.min_free_space >> 20
            )));
        }
        let account =
            os_account(script, self.default_os_user.as_deref()).map_err(SubmitError::OsUser)?;
        if let Some(a) = &account
            && switches_user(a)
        {
            if let Some(data_dir) = self.runs_dir.parent() {
                allow_traverse(data_dir);
            }
            allow_traverse(&self.runs_dir);
        }
        let id = launch.run_id.unwrap_or_default();
        let dir = self.runs_dir.join(id.to_string());
        let io = |e: std::io::Error| SubmitError::Io(e.to_string());
        {
            use std::os::unix::fs::DirBuilderExt;
            // Private: output, params and results live here.
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(io(e)),
                _ => {}
            }
        }
        std::fs::create_dir_all(dir.join(spec::ARTIFACTS)).map_err(io)?;
        if !launch.inputs.is_empty() {
            let inputs = dir.join(spec::INPUTS);
            std::fs::create_dir_all(&inputs).map_err(io)?;
            for (src, name) in &launch.inputs {
                let dest = inputs.join(name);
                if std::fs::rename(src, &dest).is_err() {
                    // Different filesystems: copy, then remove.
                    std::fs::copy(src, &dest).map_err(io)?;
                    let _ = std::fs::remove_file(src);
                }
            }
        }

        let meta = RunMeta {
            run_id: id,
            script_id: script.id.to_string(),
            script_name: script.name.clone(),
            config_hash: script.hash.clone(),
            display_argv: launch.display_argv.clone(),
            cwd: script.cwd.clone(),
            user: user.into(),
            created_at: cue_core::now_ms(),
        };
        write_private(
            &dir.join(spec::META),
            &serde_json::to_vec_pretty(&meta).unwrap_or_default(),
        )
        .map_err(io)?;
        if !launch.collect.is_empty() {
            write_private(
                &dir.join("collect.json"),
                &serde_json::to_vec(&launch.collect).unwrap_or_default(),
            )
            .map_err(io)?;
        }
        write_private(
            &dir.join(spec::PARAMS),
            launch.params_json.to_string().as_bytes(),
        )
        .map_err(io)?;

        let mut env: BTreeMap<String, String> = launch.env;
        let path = |p: &str| dir.join(p).to_string_lossy().into_owned();
        env.insert("RUN_ID".into(), id.to_string());
        env.insert("RUN_PARAMS_JSON".into(), path(spec::PARAMS));
        env.insert("RUN_ARTIFACTS_DIR".into(), path(spec::ARTIFACTS));
        env.insert("RUN_RESULT_JSON".into(), path(spec::RESULT));
        env.insert("CUE_USER".into(), user.into());
        env.insert("CUE_TRIGGER".into(), trigger.into());
        let sup = SupervisorSpec {
            argv: launch.argv,
            env,
            cwd: script.cwd.clone(),
            timeout_ms: script.timeout.map(|d| d.as_millis() as u64),
            stop_grace_ms: script.stop_grace.as_millis() as u64,
            max_output: script
                .max_output
                .or((self.default_max_output > 0).then_some(self.default_max_output)),
            mask: launch.mask,
            pty: script
                .interactive
                .then_some(spec::PtySize { cols: 80, rows: 24 }),
            // The `cue` binary makes the PTY the script's controlling terminal.
            pty_exec: if script.interactive {
                vec![
                    self.supervisor_exe.to_string_lossy().into_owned(),
                    "pty-exec".into(),
                    "--".into(),
                ]
            } else {
                Vec::new()
            },
            max_artifacts: script
                .max_artifacts
                .or((self.default_max_artifacts > 0).then_some(self.default_max_artifacts)),
            os_user: account,
        };
        write_private(
            &dir.join(spec::SPEC),
            &serde_json::to_vec(&sup).unwrap_or_default(),
        )
        .map_err(io)?;

        let row = RunRow {
            id,
            script_id: script.id.to_string(),
            script_name: script.name.clone(),
            config_hash: script.hash.clone(),
            state: RunState::Queued,
            trigger: trigger.into(),
            user: user.into(),
            concurrency_key: launch.concurrency_key,
            params: launch.display_params,
            display_argv: launch.display_argv,
            run_dir: dir,
            created_at: meta.created_at,
            started_at: None,
            ended_at: None,
            exit_code: None,
            signal: None,
            truncated: false,
            error: None,
        };
        self.store
            .insert_run(&row)
            .map_err(|e| SubmitError::Io(e.to_string()))?;
        info!("run {id} queued for {}", script.id);
        self.emit(id);
        self.pump(loaded).await;
        Ok(self.store.get_run(id).ok().flatten().unwrap_or(row))
    }

    /// Start as many queued runs as limits allow, FIFO.
    pub async fn pump(&self, loaded: &Loaded) {
        let _guard = self.pump_lock.lock().await;
        let mut running = self
            .store
            .runs_in_state(RunState::Running)
            .unwrap_or_default();
        for q in self
            .store
            .runs_in_state(RunState::Queued)
            .unwrap_or_default()
        {
            if running.len() >= self.max_concurrent as usize {
                break;
            }
            let same_script = running
                .iter()
                .filter(|r| r.script_id == q.script_id)
                .count();
            let limit = loaded
                .scripts
                .get(&q.script_id)
                .and_then(|s| s.max_concurrent);
            if limit.is_some_and(|l| same_script >= l as usize) {
                continue;
            }
            if q.concurrency_key.is_some()
                && running
                    .iter()
                    .any(|r| r.script_id == q.script_id && r.concurrency_key == q.concurrency_key)
            {
                continue;
            }
            if self.launch(&q).await {
                running.push(q);
            }
        }
    }

    async fn launch(&self, row: &RunRow) -> bool {
        let spawned = tokio::process::Command::new(&self.supervisor_exe)
            .arg("supervise")
            .arg(&row.run_dir)
            // The supervisor (and so the script) doesn't get Cue's environment.
            .env_clear()
            .envs(spec::inherited_env())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(false)
            .spawn();
        match spawned {
            Ok(mut child) => {
                let _ = self.store.mark_running(row.id, cue_core::now_ms());
                // Reap the supervisor when it exits; the watcher reads exit.json.
                tokio::spawn(async move {
                    let _ = child.wait().await;
                });
                info!("run {} started", row.id);
                self.emit(row.id);
                true
            }
            Err(e) => {
                warn!("run {}: cannot start supervisor: {e}", row.id);
                let now = cue_core::now_ms();
                let _ = self.store.finish_run(
                    row.id,
                    &ExitInfo {
                        state: RunState::Failed,
                        exit_code: None,
                        signal: None,
                        started_at: now,
                        ended_at: now,
                        truncated: false,
                        error: Some(format!("cannot start supervisor: {e}")),
                    },
                );
                self.emit(row.id);
                false
            }
        }
    }

    /// One pass over running runs: record exits and detect lost supervisors.
    pub async fn watch_once(&self, loaded: &Loaded) {
        let mut changed = false;
        for row in self
            .store
            .runs_in_state(RunState::Running)
            .unwrap_or_default()
        {
            if let Some(exit) = read_exit(&row.run_dir) {
                if self.store.finish_run(row.id, &exit).unwrap_or(false) {
                    info!("run {} finished: {:?}", row.id, exit.state);
                    self.ingest_result(&row);
                    self.run_collect(&row);
                    self.emit(row.id);
                }
                changed = true;
                continue;
            }
            let pid = std::fs::read_to_string(row.run_dir.join(spec::PID))
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok());
            let alive = match pid {
                Some(pid) => supervisor_alive(pid),
                None => {
                    cue_core::now_ms() - row.started_at.unwrap_or(row.created_at) < PID_GRACE_MS
                }
            };
            if !alive && read_exit(&row.run_dir).is_none() {
                let exit = ExitInfo {
                    state: RunState::Lost,
                    exit_code: None,
                    signal: None,
                    started_at: row.started_at.unwrap_or(0),
                    ended_at: cue_core::now_ms(),
                    truncated: false,
                    error: Some("supervisor exited without recording a result".into()),
                };
                if self.store.finish_run(row.id, &exit).unwrap_or(false) {
                    warn!("run {} lost", row.id);
                    self.emit(row.id);
                }
                changed = true;
            }
        }
        if changed {
            self.pump(loaded).await;
        }
    }

    pub async fn stop(&self, id: RunId, kill: bool) -> Result<RunRow, StopError> {
        let row = self
            .store
            .get_run(id)
            .map_err(|e| StopError::Io(e.to_string()))?
            .ok_or(StopError::NotFound)?;
        match row.state {
            RunState::Queued | RunState::Pending => {
                let now = cue_core::now_ms();
                let exit = ExitInfo {
                    state: RunState::Cancelled,
                    exit_code: None,
                    signal: None,
                    started_at: 0,
                    ended_at: now,
                    truncated: false,
                    error: None,
                };
                self.store
                    .finish_run(id, &exit)
                    .map_err(|e| StopError::Io(e.to_string()))?;
                let _ = std::fs::remove_file(row.run_dir.join(spec::SPEC));
                let _ = std::fs::remove_file(row.run_dir.join(spec::PARAMS));
                self.emit(id);
            }
            RunState::Running | RunState::Starting => {
                let cmd = if kill {
                    "{\"cmd\":\"kill\"}\n"
                } else {
                    "{\"cmd\":\"stop\"}\n"
                };
                control(&spec::socket_path(&row.run_dir), cmd)
                    .await
                    .map_err(|e| {
                        StopError::Conflict(format!(
                            "cannot reach the run's supervisor ({e}); it may be finishing"
                        ))
                    })?;
            }
            s => {
                return Err(StopError::Conflict(format!(
                    "run is already {}",
                    serde_json::to_value(s).unwrap_or_default()
                )));
            }
        }
        self.store
            .get_run(id)
            .map_err(|e| StopError::Io(e.to_string()))?
            .ok_or(StopError::NotFound)
    }
}

pub fn read_exit(dir: &Path) -> Option<ExitInfo> {
    serde_json::from_slice(&std::fs::read(dir.join(spec::EXIT)).ok()?).ok()
}

fn supervisor_alive(pid: i32) -> bool {
    rustix::process::Pid::from_raw(pid)
        .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
}

async fn control(sock: &Path, line: &str) -> std::io::Result<String> {
    let stream = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::UnixStream::connect(sock),
    )
    .await
    .map_err(|_| std::io::Error::other("timeout"))??;
    let (r, mut w) = stream.into_split();
    w.write_all(line.as_bytes()).await?;
    let mut reply = String::new();
    tokio::time::timeout(
        Duration::from_secs(5),
        BufReader::new(r).read_line(&mut reply),
    )
    .await
    .map_err(|_| std::io::Error::other("timeout"))??;
    Ok(reply)
}
