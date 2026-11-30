//! Cue HTTP server (DESIGN §12–§15): REST API, in-process runner, SQLite
//! storage, config hot-reload and the embedded web UI.

pub mod api;
mod api_auth;
pub mod auth;
#[cfg(feature = "oidc")]
pub mod httpc;
pub mod log;
#[cfg(feature = "oidc")]
pub mod oidc;
pub mod resolve;
pub mod runner;
pub mod secret;
pub mod store;
mod web;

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
        *self.scripts.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(loaded);
        *self.loaded_at.write().unwrap_or_else(|p| p.into_inner()) = cue_core::now_ms();
    }
}

pub fn app(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(|| async { "ok" }))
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
    let store =
        Arc::new(Store::open(&data_dir.join("cue.db")).map_err(|e| format!("open database: {e}"))?);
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
    Store::open(&data_dir.join("cue.db")).map_err(|e| format!("open database: {e}"))
}
