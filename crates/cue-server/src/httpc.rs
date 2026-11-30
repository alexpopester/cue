//! A minimal outbound HTTP/1.1 client for talking to the OIDC provider:
//! hyper's client half over rustls (ring) with Mozilla roots plus an
//! optional private CA. One connection per request, hard timeout, capped
//! response size. `oidc` feature only.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BODY: usize = 1024 * 1024;

pub struct HttpClient {
    tls: tokio_rustls::TlsConnector,
}

struct Target {
    https: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_url(url: &str) -> Result<Target, String> {
    let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("unsupported URL {url:?}"));
    };
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.contains('@') {
        return Err("URLs with credentials are not supported".into());
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, after) = v6.split_once(']').ok_or("bad IPv6 host")?;
        (h.to_string(), after.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p)),
            None => (authority.to_string(), None),
        }
    };
    let port = match port {
        Some(p) => p.parse().map_err(|_| format!("bad port in {url:?}"))?,
        None if https => 443,
        None => 80,
    };
    if host.is_empty() {
        return Err(format!("no host in {url:?}"));
    }
    let path = if path.starts_with('?') {
        format!("/{path}")
    } else {
        path.to_string()
    };
    Ok(Target {
        https,
        host,
        port,
        path,
    })
}

impl HttpClient {
    pub fn new(ca_file: Option<&Path>) -> Result<Self, String> {
        let mut roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        if let Some(path) = ca_file {
            let certs: Vec<CertificateDer> = CertificateDer::pem_file_iter(path)
                .map_err(|e| format!("ca_file {}: {e}", path.display()))?
                .collect::<Result<_, _>>()
                .map_err(|e| format!("ca_file {}: {e}", path.display()))?;
            if certs.is_empty() {
                return Err(format!("ca_file {}: no certificates found", path.display()));
            }
            for c in certs {
                roots
                    .add(c)
                    .map_err(|e| format!("ca_file {}: {e}", path.display()))?;
            }
        }
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
        Ok(Self {
            tls: tokio_rustls::TlsConnector::from(Arc::new(config)),
        })
    }

    pub async fn get(
        &self,
        url: &str,
        authorization: Option<&str>,
    ) -> Result<(u16, Vec<u8>), String> {
        self.request(Method::GET, url, authorization, None).await
    }

    pub async fn post_form(
        &self,
        url: &str,
        authorization: Option<&str>,
        body: &str,
    ) -> Result<(u16, Vec<u8>), String> {
        self.request(Method::POST, url, authorization, Some(body.to_string()))
            .await
    }

    async fn request(
        &self,
        method: Method,
        url: &str,
        authorization: Option<&str>,
        body: Option<String>,
    ) -> Result<(u16, Vec<u8>), String> {
        let t = parse_url(url)?;
        let host_header = if (t.https && t.port == 443) || (!t.https && t.port == 80) {
            t.host.clone()
        } else if t.host.contains(':') {
            format!("[{}]:{}", t.host, t.port)
        } else {
            format!("{}:{}", t.host, t.port)
        };
        let mut req = Request::builder()
            .method(method)
            .uri(&t.path)
            .header("host", host_header)
            .header("user-agent", concat!("cue/", env!("CARGO_PKG_VERSION")))
            .header("accept", "application/json");
        if let Some(a) = authorization {
            req = req.header("authorization", a);
        }
        if body.is_some() {
            req = req.header("content-type", "application/x-www-form-urlencoded");
        }
        let req = req
            .body(Full::new(Bytes::from(body.unwrap_or_default())))
            .map_err(|e| e.to_string())?;
        let fut = async {
            let tcp = TcpStream::connect((t.host.as_str(), t.port))
                .await
                .map_err(|e| format!("connect {}:{}: {e}", t.host, t.port))?;
            if t.https {
                let name = ServerName::try_from(t.host.clone())
                    .map_err(|_| format!("invalid TLS server name {:?}", t.host))?;
                let tls = self
                    .tls
                    .connect(name, tcp)
                    .await
                    .map_err(|e| format!("TLS with {}: {e}", t.host))?;
                send(tls, req).await
            } else {
                send(tcp, req).await
            }
        };
        tokio::time::timeout(TIMEOUT, fut)
            .await
            .map_err(|_| format!("{url}: timed out"))?
            .map_err(|e| format!("{url}: {e}"))
    }
}

async fn send<S>(io: S, req: Request<Full<Bytes>>) -> Result<(u16, Vec<u8>), String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io))
        .await
        .map_err(|e| e.to_string())?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let body = Limited::new(resp.into_body(), MAX_BODY)
        .collect()
        .await
        .map_err(|e| format!("reading response: {e}"))?
        .to_bytes();
    Ok((status, body.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::parse_url;

    #[test]
    fn parses_urls() {
        let t = parse_url("https://idp.example.com/realms/ops/token").unwrap();
        assert!(
            t.https
                && t.port == 443
                && t.host == "idp.example.com"
                && t.path == "/realms/ops/token"
        );
        let t = parse_url("http://127.0.0.1:9000").unwrap();
        assert!(!t.https && t.port == 9000 && t.path == "/");
        let t = parse_url("https://[::1]:8443/x?y=1").unwrap();
        assert!(t.host == "::1" && t.port == 8443 && t.path == "/x?y=1");
        assert!(parse_url("ftp://x").is_err());
        assert!(parse_url("https://user:pw@x/").is_err());
        assert!(parse_url("https://x:notaport/").is_err());
    }
}

#[cfg(test)]
mod ca_tests {
    use super::HttpClient;

    #[test]
    fn ca_file_errors_are_clear() {
        let dir = std::env::temp_dir().join(format!("cue-ca-{}", cue_core::ids::RunId::new()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(HttpClient::new(None).is_ok());
        let missing = HttpClient::new(Some(&dir.join("nope.pem"))).err().unwrap();
        assert!(missing.contains("nope.pem"), "{missing}");
        std::fs::write(dir.join("empty.pem"), "not a certificate\n").unwrap();
        let empty = HttpClient::new(Some(&dir.join("empty.pem"))).err().unwrap();
        assert!(empty.contains("no certificates"), "{empty}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
