//! The OIDC HTTPS client against a real local TLS server (test-only CA in
//! tests/fixtures): trusted certs work, untrusted CAs and wrong names fail,
//! and OIDC discovery works over TLS.
#![cfg(feature = "oidc")]

use std::path::PathBuf;
use std::sync::Arc;

use cue_server::httpc::HttpClient;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Serve HTTPS with `leaf` on 127.0.0.1; returns the port. Answers
/// discovery for its own issuer URL and `{"ok":true}` for anything else.
async fn tls_server(leaf: &str) -> u16 {
    let certs: Vec<CertificateDer> = CertificateDer::pem_file_iter(fixture(&format!("{leaf}.pem")))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_file(fixture(&format!("{leaf}.key"))).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = vec![0u8; 8192];
                let n = tls.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]);
                let path = head.split_whitespace().nth(1).unwrap_or("/");
                let body = if path == "/.well-known/openid-configuration" {
                    let iss = format!("https://127.0.0.1:{port}");
                    serde_json::json!({
                        "issuer": iss,
                        "authorization_endpoint": format!("{iss}/authorize"),
                        "token_endpoint": format!("{iss}/token"),
                    })
                    .to_string()
                } else {
                    r#"{"ok":true}"#.to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = tls.write_all(resp.as_bytes()).await;
                let _ = tls.shutdown().await;
            });
        }
    });
    port
}

#[tokio::test]
async fn trusted_certificate_by_ip_and_name() {
    let port = tls_server("good").await;
    let client = HttpClient::new(Some(&fixture("ca.pem"))).unwrap();
    for host in ["127.0.0.1", "localhost"] {
        let (status, body) = client
            .get(&format!("https://{host}:{port}/x"), None)
            .await
            .unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, br#"{"ok":true}"#);
    }
}

#[tokio::test]
async fn unknown_ca_is_rejected() {
    let port = tls_server("good").await;
    let client = HttpClient::new(None).unwrap();
    let err = client
        .get(&format!("https://127.0.0.1:{port}/x"), None)
        .await
        .unwrap_err();
    assert!(
        err.contains("UnknownIssuer") || err.contains("certificate"),
        "{err}"
    );
}

#[tokio::test]
async fn wrong_hostname_is_rejected() {
    let port = tls_server("wrongname").await;
    let client = HttpClient::new(Some(&fixture("ca.pem"))).unwrap();
    let err = client
        .get(&format!("https://127.0.0.1:{port}/x"), None)
        .await
        .unwrap_err();
    assert!(
        err.contains("NotValidForName") || err.contains("not valid for"),
        "{err}"
    );
}

#[tokio::test]
async fn oidc_discovery_over_tls() {
    let port = tls_server("good").await;
    let cfg = cue_core::config::OidcConfig {
        issuer: format!("https://127.0.0.1:{port}"),
        client_id: "cue".into(),
        client_secret: Some("x".into()),
        ca_file: Some(fixture("ca.pem")),
        ..Default::default()
    };
    let oidc = cue_server::oidc::Oidc::new(cfg, "https://cue.test/cb".into()).unwrap();
    let (_state, url) = oidc.begin("/".into()).await.unwrap();
    assert!(
        url.starts_with(&format!("https://127.0.0.1:{port}/authorize?")),
        "{url}"
    );
}
