//! Cue HTTP server (DESIGN §12–§15): REST API, in-process runner, SQLite
//! storage, config hot-reload and the embedded web UI.

pub mod api;
pub mod log;
pub mod resolve;
pub mod runner;
pub mod store;
mod web;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::Router;
use axum::routing::get;
use cue_core::config::{AuthMode, Loaded, ServerConfig, load_scripts, script_fingerprint};

use crate::resolve::Resolver;
use crate::runner::Runner;
use crate::store::Store;

pub struct AppState {
    pub config_dir: PathBuf,
    scripts: RwLock<Arc<Loaded>>,
    pub loaded_at: RwLock<i64>,
    pub store: Arc<Store>,
    pub runner: Arc<Runner>,
    pub resolver: Resolver,
}

impl AppState {
    pub fn loaded(&self) -> Arc<Loaded> {
        self.scripts
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn reload(&self) {
        let loaded = load_scripts(&self.config_dir);
        for e in &loaded.errors {
            warn!("config: {}: {}", e.file.display(), e.message);
        }
        info!(
            "loaded {} script(s), {} error(s)",
            loaded.scripts.len(),
            loaded.errors.len()
        );
        *self.scripts.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(loaded);
        *self.loaded_at.write().unwrap_or_else(|p| p.into_inner()) = cue_core::now_ms();
    }
}

pub fn app(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(|| async { "ok" }))
        .nest("/api/v1", api::router())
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
    let store =
        Arc::new(Store::open(&data_dir.join("cue.db")).map_err(|e| format!("open database: {e}"))?);
    let runner = Arc::new(Runner::new(
        store.clone(),
        runs_dir,
        opts.supervisor_exe.clone(),
        cfg.runner.max_concurrent,
    ));
    let state = Arc::new(AppState {
        config_dir: opts.config_dir.clone(),
        scripts: RwLock::new(Arc::new(Loaded::default())),
        loaded_at: RwLock::new(0),
        store,
        runner,
        resolver: Resolver::new(),
    });
    state.reload();
    Ok(state)
}

/// Background loops: run watcher (exits, lost runs, queue) and config reload.
pub fn spawn_background(state: Arc<AppState>) {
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
        let mut last = script_fingerprint(&state.config_dir);
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let now = script_fingerprint(&state.config_dir);
            if now != last {
                last = now;
                state.reload();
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
    axum::serve(listener, app(state))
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
