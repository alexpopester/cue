Test-only TLS fixtures for `tests/tls.rs`. These keys protect nothing; they
exist so the OIDC HTTPS client can be tested against a local TLS server.

- `ca.pem`: test CA (its key was deleted after signing)
- `good.pem` / `good.key`: leaf for `localhost` and `127.0.0.1`
- `wrongname.pem` / `wrongname.key`: leaf for `wrong.example` only

Regenerate with openssl (P-256, 100-year validity); see git history.
