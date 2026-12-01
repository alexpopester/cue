//! Cue HTTP server (DESIGN §12–§15): REST API, in-process runner, SQLite
//! storage, config hot-reload and the embedded web UI.

pub mod api;
mod api_auth;
mod api_ops;
mod api_term;
pub mod api_uploads;
pub mod artifacts;
pub mod auth;
pub mod collect;
pub mod encoding;
pub mod httpc;
pub mod log;
pub mod metrics;
pub mod notify;
#[cfg(feature = "oidc")]
pub mod oidc;
pub mod resolve;
pub mod retention;
pub mod runner;
pub mod schedules;
pub mod secret;
pub mod store;
mod web;
pub mod ws;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::Router;
use axum::routing::get;
use cue_core::access::AccessConfig;
use cue_core::config::{
    AuthMode, ConfigError, Loaded, ServerConfig, load_scripts, script_fingerprint,
};

use crate::auth::Auth;
use crate::resolve::Resolver;
use crate::runner::Runner;
use crate::store::Store;

pub struct AppState {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub retention: cue_core::config::RetentionConfig,
    pub metrics: metrics::Metrics,
    pub links: artifacts::LinkSigner,
    pub notifier: Arc<notify::Notifier>,
    pub subscriptions: cue_core::config::SubscriptionsConfig,
    pub metrics_cfg: cue_core::config::MetricsConfig,
    scripts: RwLock<Arc<Loaded>>,
    pub loaded_at: RwLock<i64>,
    pub store: Arc<Store>,
    pub runner: Arc<Runner>,
    pub resolver: Resolver,
    pub auth: Auth,
    #[cfg(feature = "oidc")]
    pub oidc: Option<oidc::Oidc>,
    /// Config files as of the last reload (taken before loading, so edits
    /// during a load trigger another).
    fingerprint: std::sync::Mutex<Vec<(PathBuf, Option<std::time::SystemTime>)>>,
}

impl AppState {
    pub fn loaded(&self) -> Arc<Loaded> {
        self.scripts
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Personal subscriptions to notify about `row`'s `event`: only users who
    /// could see the run (`view_runs:all`, or `:own` and it's theirs), and
    /// only URLs still on the admin's allowed list.
    pub fn personal_targets(
        &self,
        row: &store::RunRow,
        event: &str,
    ) -> Vec<(String, cue_core::config::ChannelConfig)> {
        use cue_core::access::Perm;
        let loaded = self.loaded();
        let Some(script) = loaded.scripts.get(&row.script_id) else {
            return Vec::new();
        };
        let access = self.auth.access();
        self.store
            .subscriptions_for_script(&row.script_id)
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.events.iter().any(|e| e == event))
            .filter(|s| !s.user_disabled && self.subscriptions.allows(&s.url))
            .filter(|s| {
                if self.auth.mode() == AuthMode::None {
                    return true;
                }
                let p = access.principal(&s.user, &s.user_groups);
                let perms = access.script_perms(&p, script.id.as_str(), &script.tags);
                perms.has(Perm::ViewRunsAll) || (perms.has(Perm::ViewRunsOwn) && row.user == s.user)
            })
            .map(|s| {
                let ch = cue_core::config::ChannelConfig {
                    kind: s.channel_kind(),
                    url: s.url.clone(),
                    secret_file: None,
                    secret: None,
                };
                (format!("{}#{}", s.user, s.id), ch)
            })
            .collect()
    }

    /// One retention pass with the current config (DESIGN §11.4).
    pub fn prune_now(&self) -> Result<retention::PruneReport, store::DbError> {
        api_uploads::expire(self);
        if let Err(e) = self
            .store
            .expire_idempotency(cue_core::now_ms() - 24 * 3600 * 1000)
        {
            warn!("expiring idempotency keys: {e}");
        }
        let loaded = self.loaded();
        let overrides = |id: &str| {
            loaded
                .scripts
                .get(id)
                .map(|s| s.retention)
                .unwrap_or_default()
        };
        let report = retention::prune(
            &self.store,
            &self.runner.runs_dir,
            &self.retention,
            &overrides,
            cue_core::now_ms(),
        )?;
        if report != retention::PruneReport::default() {
            info!(
                "retention: removed {} run(s), {} artifact dir(s), {} audit event(s)",
                report.runs, report.artifact_dirs, report.audit
            );
        }
        Ok(report)
    }

    pub fn reload(&self) {
        *self.fingerprint.lock().unwrap_or_else(|p| p.into_inner()) =
            script_fingerprint(&self.config_dir);
        let mut loaded = load_scripts(&self.config_dir);
        // A broken access.toml keeps the previous grants (fail closed: never
        // fall back to "no rules" = admins only, but never widen either).
        match AccessConfig::load(&self.config_dir) {
            Ok(a) => self.auth.set_access(a),
            Err(e) if self.auth.mode() != AuthMode::None => loaded.errors.push(ConfigError {
                file: self.config_dir.join("access.toml"),
                message: e,
            }),
            Err(_) => {}
        }
        for e in &loaded.errors {
            warn!("config: {}: {}", e.file.display(), e.message);
        }
        info!(
            "loaded {} script(s), {} error(s)",
            loaded.scripts.len(),
            loaded.errors.len()
        );
        self.metrics.record_reload(!loaded.errors.is_empty());
        *self.scripts.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(loaded);
        *self.loaded_at.write().unwrap_or_else(|p| p.into_inner()) = cue_core::now_ms();
    }
}

/// Ready to serve runs: the database takes writes, the runs dir is
/// writable and the config has loaded. 503 names the failing check.
async fn readyz(
    axum::extract::State(st): axum::extract::State<Arc<AppState>>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let st2 = st.clone();
    let (db, runs, disk) = tokio::task::spawn_blocking(move || {
        let db = st2.store.check_writable().map_err(|e| e.to_string());
        let probe = st2
            .runner
            .runs_dir
            .join(format!(".readyz-{}", std::process::id()));
        let runs = std::fs::write(&probe, b"").map_err(|e| e.to_string());
        let _ = std::fs::remove_file(&probe);
        let disk = match st2.runner.disk() {
            Ok((_, false)) => Ok(()),
            Ok((free, true)) => Err(format!("only {} MB free", free >> 20)),
            Err(e) => Err(e),
        };
        (db, runs, disk)
    })
    .await
    .unwrap_or_else(|e| (Err(e.to_string()), Err(e.to_string()), Err(e.to_string())));
    let config: Result<(), String> = if *st.loaded_at.read().unwrap_or_else(|p| p.into_inner()) > 0
    {
        Ok(())
    } else {
        Err("not loaded yet".into())
    };
    let mut ready = true;
    let mut checks = serde_json::Map::new();
    for (name, r) in [
        ("database", db),
        ("runs_dir", runs),
        ("disk", disk),
        ("config", config),
    ] {
        if let Err(e) = &r {
            ready = false;
            warn!("readyz: {name}: {e}");
        }
        // Unauthenticated endpoint: say what failed, not the details.
        checks.insert(
            name.into(),
            (if r.is_ok() { "ok" } else { "failed" }).into(),
        );
    }
    let status = if ready {
        axum::http::StatusCode::OK
    } else {
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        serde_json::json!({"status": if ready { "ready" } else { "not_ready" }, "checks": checks})
            .to_string(),
    )
        .into_response()
}

pub fn app(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(readyz))
        .route("/metrics", get(api_ops::metrics))
        .route("/a/{token}", get(api_ops::signed_artifact))
        .nest(
            "/api/v1",
            api::router().layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth::middleware,
            )),
        )
        .fallback(web::serve)
        .with_state(state)
}

pub struct ServeOptions {
    pub config_dir: PathBuf,
    pub listen: Option<SocketAddr>,
    /// Binary to run as `<exe> supervise <run-dir>` (normally `cue` itself).
    pub supervisor_exe: PathBuf,
}

fn resolve_dir(base: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

pub fn build_state(opts: &ServeOptions, cfg: &ServerConfig) -> Result<Arc<AppState>, String> {
    let data_dir = resolve_dir(&opts.config_dir, &cfg.data_dir);
    let runs_dir = data_dir.join("runs");
    std::fs::create_dir_all(&runs_dir)
        .map_err(|e| format!("cannot create {}: {e}", runs_dir.display()))?;
    let store = Arc::new(open_private_store(&data_dir)?);
    if rustix::process::geteuid().is_root() && cfg.runner.os_user.is_none() {
        warn!(
            "running as root without [runner] os_user: scripts without their own os_user run as root"
        );
    }
    let access = match AccessConfig::load(&opts.config_dir) {
        Ok(a) => a,
        Err(e) if cfg.auth.mode != AuthMode::None => return Err(e),
        Err(_) => AccessConfig::default(),
    };
    #[cfg(feature = "oidc")]
    let oidc = match cfg.auth.mode {
        AuthMode::Oidc => Some(oidc::Oidc::new(
            cfg.auth.oidc.clone(),
            cfg.oidc_redirect_uri().unwrap_or_default(),
        )?),
        _ => None,
    };
    #[cfg(not(feature = "oidc"))]
    if cfg.auth.mode == AuthMode::Oidc {
        return Err("auth.mode = \"oidc\" but this cue binary was built without OIDC support; rebuild with `--features oidc`".into());
    }
    let mut runner = Runner::new(
        store.clone(),
        runs_dir,
        opts.supervisor_exe.clone(),
        cfg.runner.max_concurrent,
    );
    runner.default_max_output = cfg.runner.max_output;
    runner.min_free_space = cfg.runner.min_free_space;
    runner.default_max_artifacts = cfg.runner.max_artifacts;
    runner.default_os_user = cfg.runner.os_user.clone();
    runner.collect_roots = cfg
        .allowed_collect_roots
        .iter()
        .map(|p| resolve_dir(&opts.config_dir, p))
        .collect();
    let runner = Arc::new(runner);
    let state = Arc::new(AppState {
        config_dir: opts.config_dir.clone(),
        data_dir: data_dir.clone(),
        retention: cfg.retention.clone(),
        metrics: metrics::Metrics::default(),
        links: artifacts::LinkSigner::new(),
        subscriptions: cfg.subscriptions.clone(),
        notifier: Arc::new(notify::Notifier::new(
            cfg.channels.clone(),
            cfg.notify.clone(),
            cfg.public_url.clone(),
            None,
        )?),
        metrics_cfg: cfg.metrics.clone(),
        scripts: RwLock::new(Arc::new(Loaded::default())),
        loaded_at: RwLock::new(0),
        store,
        runner,
        resolver: Resolver::new().with_os_user(cfg.runner.os_user.clone()),
        auth: Auth::new(cfg.auth.clone(), cfg.public_url.as_deref(), access),
        #[cfg(feature = "oidc")]
        oidc,
        fingerprint: Default::default(),
    });
    state.reload();
    Ok(state)
}

/// Background loops: run watcher (exits, lost runs, queue) and config reload.
pub fn spawn_background(state: Arc<AppState>) {
    // Scheduler: once a second (cron has minute resolution; `every` and `at`
    // can be finer).
    let st = state.clone();
    tokio::spawn(async move {
        loop {
            schedules::tick(&st, cue_core::now_ms()).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    // Notifications: run events to channels (DESIGN §11.2).
    let st = state.clone();
    tokio::spawn(async move {
        let mut events = st.runner.events.subscribe();
        loop {
            match events.recv().await {
                Ok(row) => {
                    if notify::event_for(&row).is_none() {
                        continue;
                    }
                    let loaded = st.loaded();
                    let script = loaded.scripts.get(&row.script_id);
                    let rules = script.map(|s| s.notify.clone()).unwrap_or_default();
                    let tags = script.map(|s| s.tags.clone()).unwrap_or_default();
                    let result = if row.state.is_terminal() {
                        st.store.run_result(row.id).ok().and_then(|r| r.0)
                    } else {
                        None
                    };
                    st.notifier.dispatch(&row, &rules, &tags, result, &|event| {
                        st.personal_targets(&row, event)
                    });
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    warn!("notify: dropped {n} run event(s) under load");
                }
                Err(_) => return,
            }
        }
    });
    // Metrics: count runs as they finish.
    let st = state.clone();
    tokio::spawn(async move {
        let mut events = st.runner.events.subscribe();
        loop {
            match events.recv().await {
                Ok(row) if row.state.is_terminal() => {
                    let state_name = serde_json::to_value(row.state)
                        .ok()
                        .and_then(|v| v.as_str().map(String::from))
                        .unwrap_or_default();
                    let duration = match (row.started_at, row.ended_at) {
                        (Some(s), Some(e)) if e >= s => Some((e - s) as f64 / 1000.0),
                        _ => None,
                    };
                    st.metrics.record_run(&row.script_id, &state_name, duration);
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return,
            }
        }
    });
    let st = state.clone();
    tokio::spawn(async move {
        loop {
            let loaded = st.loaded();
            st.runner.watch_once(&loaded).await;
            st.runner.pump(&loaded).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    tokio::spawn(async move {
        let mut ticks: u64 = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            ticks += 1;
            let now = script_fingerprint(&state.config_dir);
            let changed = *state.fingerprint.lock().unwrap_or_else(|p| p.into_inner()) != now;
            if changed {
                state.reload();
            }
            if ticks.is_multiple_of(300) {
                let _ = state.store.delete_expired_sessions(cue_core::now_ms());
            }
            // Retention: shortly after startup, then hourly.
            if ticks == 30 || ticks.is_multiple_of(1800) {
                let st = state.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Err(e) = st.prune_now() {
                        warn!("retention failed: {e}");
                    }
                })
                .await;
            }
        }
    });
}

pub async fn serve(opts: ServeOptions) -> Result<(), String> {
    let cfg = ServerConfig::load(&opts.config_dir)?;
    let listen = opts.listen.unwrap_or(cfg.listen);
    if cfg.auth.mode == AuthMode::None && !listen.ip().is_loopback() {
        return Err(format!(
            "refusing to listen on {listen} with auth.mode = \"none\": anyone who can reach it could run scripts. \
             Bind to 127.0.0.1 or configure authentication."
        ));
    }
    let state = build_state(&opts, &cfg)?;
    spawn_background(state.clone());
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|e| format!("bind {listen}: {e}"))?;
    info!(
        "listening on http://{}",
        listener.local_addr().map_err(|e| e.to_string())?
    );
    axum::serve(
        listener,
        app(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
        .with_graceful_shutdown(async {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = async { match term.as_mut() { Some(t) => { t.recv().await; } None => std::future::pending().await } } => {}
            }
            info!("shutting down; running scripts keep running under their supervisors");
        })
        .await
        .map_err(|e| e.to_string())
}

/// Open the database a server with this config dir would use (for the CLI).
pub fn open_store(config_dir: &Path) -> Result<Store, String> {
    let cfg = ServerConfig::load(config_dir)?;
    let data_dir = resolve_dir(config_dir, &cfg.data_dir);
    std::fs::create_dir_all(&data_dir)
        .map_err(|e| format!("cannot create {}: {e}", data_dir.display()))?;
    open_private_store(&data_dir)
}

/// The data dir holds the database, every run's output and in-flight
/// secrets (`params.json`), so it is private to Cue's user: 0700, and the
/// database files 0600. Existing, looser permissions are tightened.
fn open_private_store(data_dir: &Path) -> Result<Store, String> {
    use std::os::unix::fs::PermissionsExt;
    // Not fatal: Cue may not own a directory an admin set up for it.
    let private = |p: &Path, mode: u32| {
        if let Err(e) = std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)) {
            warn!("cannot restrict {} to {mode:o}: {e}", p.display());
        }
    };
    private(data_dir, 0o700);
    let db = data_dir.join("cue.db");
    let store = Store::open(&db).map_err(|e| format!("open database: {e}"))?;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let p = PathBuf::from(format!("{}{suffix}", db.display()));
        if p.exists() {
            private(&p, 0o600);
        }
    }
    Ok(store)
}
