//! A minimal outbound HTTP/1.1 client (OIDC provider, notifications):
//! hyper's client half, plus rustls (ring) with Mozilla roots and an
//! optional private CA when built with the `tls` feature. One connection per
//! request, hard timeout, capped response size.

use std::path::Path;
use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BODY: usize = 1024 * 1024;

pub struct HttpClient {
    #[cfg(feature = "tls")]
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

#[cfg(feature = "tls")]
fn tls_connector(ca_file: Option<&Path>) -> Result<tokio_rustls::TlsConnector, String> {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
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
    let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| e.to_string())?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(tokio_rustls::TlsConnector::from(std::sync::Arc::new(
        config,
    )))
}

impl HttpClient {
    pub fn new(ca_file: Option<&Path>) -> Result<Self, String> {
        #[cfg(feature = "tls")]
        return Ok(Self {
            tls: tls_connector(ca_file)?,
        });
        #[cfg(not(feature = "tls"))]
        {
            let _ = ca_file;
            Ok(Self {})
        }
    }

    pub async fn get(
        &self,
        url: &str,
        authorization: Option<&str>,
    ) -> Result<(u16, Vec<u8>), String> {
        let headers: Vec<(&str, String)> = authorization
            .map(|a| vec![("authorization", a.to_string())])
            .unwrap_or_default();
        self.request(Method::GET, url, &headers, None).await
    }

    pub async fn post_form(
        &self,
        url: &str,
        authorization: Option<&str>,
        body: &str,
    ) -> Result<(u16, Vec<u8>), String> {
        let mut headers = vec![(
            "content-type",
            "application/x-www-form-urlencoded".to_string(),
        )];
        if let Some(a) = authorization {
            headers.push(("authorization", a.to_string()));
        }
        self.request(Method::POST, url, &headers, Some(body.as_bytes().to_vec()))
            .await
    }

    /// POST arbitrary bytes with the given headers (include content-type).
    pub async fn post(
        &self,
        url: &str,
        headers: &[(&str, String)],
        body: Vec<u8>,
    ) -> Result<(u16, Vec<u8>), String> {
        self.request(Method::POST, url, headers, Some(body)).await
    }

    async fn request(
        &self,
        method: Method,
        url: &str,
        headers: &[(&str, String)],
        body: Option<Vec<u8>>,
    ) -> Result<(u16, Vec<u8>), String> {
        let t = parse_url(url)?;
        #[cfg(not(feature = "tls"))]
        if t.https {
            return Err(format!(
                "{url}: this build of cue has no TLS support (rebuild with --features tls)"
            ));
        }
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
        for (k, v) in headers {
            req = req.header(*k, v.as_str());
        }
        let req = req
            .body(Full::new(Bytes::from(body.unwrap_or_default())))
            .map_err(|e| e.to_string())?;
        let fut = async {
            let tcp = TcpStream::connect((t.host.as_str(), t.port))
                .await
                .map_err(|e| format!("connect {}:{}: {e}", t.host, t.port))?;
            #[cfg(feature = "tls")]
            if t.https {
                let name = rustls::pki_types::ServerName::try_from(t.host.clone())
                    .map_err(|_| format!("invalid TLS server name {:?}", t.host))?;
                let tls = self
                    .tls
                    .connect(name, tcp)
                    .await
                    .map_err(|e| format!("TLS with {}: {e}", t.host))?;
                return send(tls, req).await;
            }
            send(tcp, req).await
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

#[cfg(all(test, feature = "tls"))]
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
