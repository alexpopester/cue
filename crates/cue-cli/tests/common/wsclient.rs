//! A tiny blocking WebSocket client for tests (masked frames out).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct Ws {
    s: TcpStream,
}

pub enum Frame {
    Binary(Vec<u8>),
    Text(String),
    Close,
}

impl Ws {
    /// Connect and upgrade; `Err(status line + body)` if refused.
    pub fn connect(port: u16, path: &str, extra: &[(&str, &str)]) -> Result<Ws, String> {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        let mut req = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n"
        );
        for (k, v) in extra {
            req += &format!("{k}: {v}\r\n");
        }
        req += "\r\n";
        s.write_all(req.as_bytes()).unwrap();
        // Read the response head byte by byte so no frame bytes are consumed.
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if s.read(&mut b).unwrap_or(0) == 0 {
                break;
            }
            head.push(b[0]);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        if !head.starts_with("HTTP/1.1 101") {
            // Read just the body; the server keeps the connection alive.
            let len = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            let mut body = vec![0u8; len];
            let _ = s.read_exact(&mut body);
            return Err(format!(
                "{} {}",
                head.lines().next().unwrap_or(""),
                String::from_utf8_lossy(&body)
            ));
        }
        assert!(head.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "{head}");
        Ok(Ws { s })
    }

    pub fn send_text(&mut self, text: &str) {
        let key = [9u8, 8, 7, 6];
        let p = text.as_bytes();
        let mut f = vec![0x81];
        if p.len() < 126 {
            f.push(0x80 | p.len() as u8);
        } else {
            f.push(0x80 | 126);
            f.extend_from_slice(&(p.len() as u16).to_be_bytes());
        }
        f.extend_from_slice(&key);
        f.extend(p.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
        self.s.write_all(&f).unwrap();
    }

    pub fn read(&mut self) -> Option<Frame> {
        let mut h = [0u8; 2];
        self.s.read_exact(&mut h).ok()?;
        let len = match h[1] & 0x7F {
            126 => {
                let mut b = [0u8; 2];
                self.s.read_exact(&mut b).ok()?;
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                self.s.read_exact(&mut b).ok()?;
                u64::from_be_bytes(b) as usize
            }
            n => n as usize,
        };
        let mut p = vec![0u8; len];
        self.s.read_exact(&mut p).ok()?;
        Some(match h[0] & 0x0F {
            0x2 => Frame::Binary(p),
            0x1 => Frame::Text(String::from_utf8_lossy(&p).into_owned()),
            0x8 => Frame::Close,
            _ => Frame::Binary(Vec::new()),
        })
    }

    /// Read terminal output until it contains `needle` (returns all output).
    pub fn read_until(&mut self, acc: &mut String, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !acc.contains(needle) {
            assert!(
                Instant::now() < deadline,
                "never saw {needle:?}; got {acc:?}"
            );
            match self.read() {
                Some(Frame::Binary(b)) => acc.push_str(&String::from_utf8_lossy(&b)),
                Some(Frame::Text(_)) => {}
                Some(Frame::Close) | None => panic!("closed before {needle:?}; got {acc:?}"),
            }
        }
    }

    /// Read until the server closes; returns the remaining output.
    pub fn read_to_close(&mut self) -> String {
        let mut acc = String::new();
        while let Some(f) = self.read() {
            match f {
                Frame::Binary(b) => acc.push_str(&String::from_utf8_lossy(&b)),
                Frame::Close => break,
                Frame::Text(_) => {}
            }
        }
        acc
    }
}
