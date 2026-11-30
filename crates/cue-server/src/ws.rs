//! A minimal WebSocket server (RFC 6455) for the interactive terminal,
//! instead of tungstenite (~17 crates). Server side only: the handshake on
//! top of hyper's connection upgrade, masked client frames in, unmasked
//! frames out, fragmentation, ping/pong and close. No extensions.

use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt};

pub const OP_CONT: u8 = 0x0;
pub const OP_TEXT: u8 = 0x1;
pub const OP_BINARY: u8 = 0x2;
pub const OP_CLOSE: u8 = 0x8;
pub const OP_PING: u8 = 0x9;
pub const OP_PONG: u8 = 0xA;
/// Largest message we accept from a client (keystrokes are tiny).
const MAX_MESSAGE: usize = 1024 * 1024;
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

pub fn accept_key(key: &str) -> String {
    crate::encoding::b64_std(&Sha1::digest(format!("{key}{GUID}").as_bytes()))
}

/// One unfragmented, unmasked server frame.
pub fn frame(op: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(payload.len() + 10);
    f.push(0x80 | op);
    match payload.len() {
        n if n < 126 => f.push(n as u8),
        n if n <= 0xFFFF => {
            f.push(126);
            f.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            f.push(127);
            f.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    f.extend_from_slice(payload);
    f
}

fn bad(msg: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg.to_string())
}

/// Reads client messages, reassembling fragments.
pub struct Reader<R> {
    r: R,
    partial: Option<(u8, Vec<u8>)>,
}

impl<R: AsyncRead + Unpin> Reader<R> {
    pub fn new(r: R) -> Self {
        Self { r, partial: None }
    }

    /// The next message; `Ok(None)` when the connection ends cleanly.
    pub async fn next(&mut self) -> std::io::Result<Option<Message>> {
        loop {
            let mut h = [0u8; 2];
            if self.r.read(&mut h[..1]).await? == 0 {
                return Ok(None);
            }
            self.r.read_exact(&mut h[1..]).await?;
            let (fin, op) = (h[0] & 0x80 != 0, h[0] & 0x0F);
            if h[0] & 0x70 != 0 {
                return Err(bad("reserved bits set (no extensions are negotiated)"));
            }
            if h[1] & 0x80 == 0 {
                return Err(bad("client frames must be masked"));
            }
            let len = match h[1] & 0x7F {
                126 => u64::from(self.r.read_u16().await?),
                127 => self.r.read_u64().await?,
                n => u64::from(n),
            };
            let pending = self.partial.as_ref().map_or(0, |(_, b)| b.len());
            if len > MAX_MESSAGE as u64 || pending + len as usize > MAX_MESSAGE {
                return Err(bad("message too large"));
            }
            let mut key = [0u8; 4];
            self.r.read_exact(&mut key).await?;
            let mut payload = vec![0u8; len as usize];
            self.r.read_exact(&mut payload).await?;
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= key[i % 4];
            }
            let msg = match op {
                OP_PING => Message::Ping(payload),
                OP_PONG => Message::Pong(payload),
                OP_CLOSE => Message::Close,
                OP_TEXT | OP_BINARY if self.partial.is_some() => {
                    return Err(bad("new message before the previous one finished"));
                }
                OP_TEXT | OP_BINARY | OP_CONT => {
                    let (kind, mut data) = match (op, self.partial.take()) {
                        (OP_CONT, Some(p)) => p,
                        (OP_CONT, None) => return Err(bad("continuation without a message")),
                        (op, _) => (op, Vec::new()),
                    };
                    data.extend_from_slice(&payload);
                    if !fin {
                        self.partial = Some((kind, data));
                        continue;
                    }
                    if kind == OP_TEXT {
                        Message::Text(
                            String::from_utf8(data).map_err(|_| bad("text is not UTF-8"))?,
                        )
                    } else {
                        Message::Binary(data)
                    }
                }
                _ => return Err(bad("unknown opcode")),
            };
            return Ok(Some(msg));
        }
    }
}

/// Validate a WebSocket upgrade request. On success returns the 101
/// response to send and the future that yields the upgraded connection.
#[allow(clippy::result_large_err)]
pub fn handshake(req: &mut Request) -> Result<(Response, hyper::upgrade::OnUpgrade), Response> {
    let h = req.headers();
    let has = |name: header::HeaderName, needle: &str| {
        h.get_all(name)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case(needle)))
    };
    let key = h
        .get("sec-websocket-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let ok = has(header::UPGRADE, "websocket")
        && has(header::CONNECTION, "upgrade")
        && h.get("sec-websocket-version").and_then(|v| v.to_str().ok()) == Some("13");
    let (true, Some(key)) = (ok, key) else {
        return Err(crate::api::problem(
            StatusCode::BAD_REQUEST,
            "WebSocket required",
            "this endpoint needs a WebSocket (version 13) upgrade",
        ));
    };
    let on_upgrade = hyper::upgrade::on(req);
    let mut resp = StatusCode::SWITCHING_PROTOCOLS.into_response();
    let rh = resp.headers_mut();
    rh.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    rh.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    if let Ok(v) = HeaderValue::from_str(&accept_key(&key)) {
        rh.insert("sec-websocket-accept", v);
    }
    Ok((resp, on_upgrade))
}

#[cfg(test)]
#[path = "ws_tests.rs"]
mod tests;
