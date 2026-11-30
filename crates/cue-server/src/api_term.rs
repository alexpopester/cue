//! The interactive terminal (DESIGN §7): `GET /runs/{id}/terminal` upgrades
//! to a WebSocket. Server -> client: the run's PTY output as binary frames
//! (replayed from the start, so a reconnecting terminal can redraw).
//! Client -> server: JSON text frames `{"type":"input","data":"..."}` and
//! `{"type":"resize","cols":N,"rows":N}`, forwarded to the supervisor.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Extension, Path, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cue_core::access::Perm;
use cue_core::spec::{self, Control, FrameReader, Stream};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::AppState;
use crate::api::problem;
use crate::auth::Identity;
use crate::store::RunRow;
use crate::ws::{self, Message, OP_BINARY, OP_CLOSE, OP_PONG};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/runs/{id}/terminal", get(terminal))
}

async fn terminal(
    State(st): State<Arc<AppState>>,
    Extension(id): Extension<Identity>,
    Path(run_id): Path<String>,
    mut req: Request,
) -> Response {
    // Browsers send cookies on cross-site WebSocket upgrades and CSRF rules
    // don't apply to GET, so the origin must be ours.
    let h = |n: header::HeaderName| req.headers().get(n).and_then(|v| v.to_str().ok());
    if let (Some(origin), Some(host)) = (h(header::ORIGIN), h(header::HOST))
        && crate::auth::host_of(origin) != host
    {
        return problem(
            StatusCode::FORBIDDEN,
            "Forbidden",
            "cross-origin terminal connection",
        );
    }
    let row = match crate::api::visible_run(&st, &id, &run_id) {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    let loaded = st.loaded();
    let Some(script) = loaded.scripts.get(&row.script_id).filter(|s| s.interactive) else {
        return problem(
            StatusCode::CONFLICT,
            "Not interactive",
            "this run has no terminal",
        );
    };
    // Typing into a run is control over it: its owner (with run_interactive) or an admin.
    let allowed =
        id.admin() || (st.auth.perms(&id, script).has(Perm::RunInteractive) && row.user == id.user);
    if !allowed {
        return problem(
            StatusCode::FORBIDDEN,
            "Forbidden",
            "you may not use this run's terminal",
        );
    }
    let (resp, on_upgrade) = match ws::handshake(&mut req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    tokio::spawn(async move {
        if let Ok(upgraded) = on_upgrade.await {
            session(st, row, TokioIo::new(upgraded)).await;
        }
    });
    resp
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMsg {
    Input { data: String },
    Resize { cols: u16, rows: u16 },
}

/// A persistent connection to the supervisor's control socket.
struct Ctl {
    sock: PathBuf,
    conn: Option<(
        BufReader<tokio::net::unix::OwnedReadHalf>,
        tokio::net::unix::OwnedWriteHalf,
    )>,
}

impl Ctl {
    async fn send(&mut self, cmd: &Control) {
        let line = match serde_json::to_string(cmd) {
            Ok(l) => l + "\n",
            Err(_) => return,
        };
        for _ in 0..2 {
            if self.conn.is_none() {
                match tokio::net::UnixStream::connect(&self.sock).await {
                    Ok(s) => {
                        let (r, w) = s.into_split();
                        self.conn = Some((BufReader::new(r), w));
                    }
                    // The run has ended: nothing to type into.
                    Err(_) => return,
                }
            }
            if let Some((r, w)) = self.conn.as_mut() {
                let mut reply = String::new();
                if w.write_all(line.as_bytes()).await.is_ok()
                    && r.read_line(&mut reply).await.unwrap_or(0) > 0
                {
                    return;
                }
            }
            self.conn = None; // reconnect once
        }
    }
}

async fn session<IO>(st: Arc<AppState>, row: RunRow, io: IO)
where
    IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    let (rd, mut wr) = tokio::io::split(io);
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
    // One writer: output frames, pongs and the final close.
    let writer = tokio::spawn(async move {
        while let Some(f) = rx.recv().await {
            let closing = f.first() == Some(&(0x80 | OP_CLOSE));
            if wr.write_all(&f).await.is_err() || closing {
                break;
            }
        }
        let _ = wr.shutdown().await;
    });
    let tail = tokio::spawn(tail_pty(st, row.clone(), tx.clone()));
    let mut ctl = Ctl {
        sock: spec::socket_path(&row.run_dir),
        conn: None,
    };
    let mut reader = ws::Reader::new(rd);
    loop {
        match reader.next().await {
            Ok(Some(Message::Text(t))) => match serde_json::from_str::<ClientMsg>(&t) {
                Ok(ClientMsg::Input { data }) => ctl.send(&Control::Input { data }).await,
                Ok(ClientMsg::Resize { cols, rows }) => {
                    ctl.send(&Control::Resize { cols, rows }).await
                }
                Err(_) => {}
            },
            Ok(Some(Message::Ping(p))) => {
                let _ = tx.send(ws::frame(OP_PONG, &p)).await;
            }
            Ok(Some(Message::Close)) | Ok(None) | Err(_) => break,
            Ok(Some(_)) => {}
        }
    }
    tail.abort();
    let _ = tx.send(ws::frame(OP_CLOSE, &[])).await;
    drop(tx);
    let _ = writer.await;
}

/// Send the run's PTY output from the start, then follow it until the run
/// ends; then close the connection.
async fn tail_pty(st: Arc<AppState>, row: RunRow, tx: mpsc::Sender<Vec<u8>>) {
    let path = row.run_dir.join(spec::FRAMES);
    let mut reader = FrameReader::new();
    let mut pos: u64 = 0;
    let mut buf = Vec::new();
    loop {
        let done = st
            .store
            .get_run(row.id)
            .ok()
            .flatten()
            .is_some_and(|r| r.state.is_terminal());
        buf.clear();
        if let Ok(mut f) = tokio::fs::File::open(&path).await
            && f.seek(std::io::SeekFrom::Start(pos)).await.is_ok()
        {
            let _ = f.read_to_end(&mut buf).await;
        }
        pos += buf.len() as u64;
        for frame in reader.feed(&buf) {
            if frame.stream == Stream::Pty
                && !frame.data.is_empty()
                && tx.send(ws::frame(OP_BINARY, &frame.data)).await.is_err()
            {
                return;
            }
        }
        if done && buf.is_empty() {
            let _ = tx.send(ws::frame(OP_CLOSE, &[])).await;
            return;
        }
        if buf.is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}
