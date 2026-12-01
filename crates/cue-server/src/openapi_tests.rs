//! docs/openapi.json documents exactly the routes under /api/v1 (DESIGN §12).
//! axum can't list its routes, so they're read from the source files.

use std::collections::BTreeSet;

const API_SOURCES: [(&str, &str); 5] = [
    ("api.rs", include_str!("api.rs")),
    ("api_auth.rs", include_str!("api_auth.rs")),
    ("api_ops.rs", include_str!("api_ops.rs")),
    ("api_term.rs", include_str!("api_term.rs")),
    ("api_uploads.rs", include_str!("api_uploads.rs")),
];

/// Paths of every `.route("…", …)` call; axum's `{*rest}` becomes `{rest}`.
fn routes_in(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(i) = rest.find(".route(") {
        rest = rest[i + 7..].trim_start();
        if let Some(body) = rest.strip_prefix('"')
            && let Some(end) = body.find('"')
        {
            out.push(body[..end].replace("{*", "{"));
        }
    }
    out
}

#[test]
fn every_route_is_documented_and_nothing_else() {
    let mut code = BTreeSet::new();
    for (file, src) in API_SOURCES {
        let found = routes_in(src);
        assert!(!found.is_empty(), "no routes found in {file}");
        code.extend(found);
    }
    let spec: serde_json::Value = serde_json::from_str(crate::api::OPENAPI).expect("valid JSON");
    let documented: BTreeSet<String> = spec["paths"]
        .as_object()
        .expect("paths")
        .keys()
        .cloned()
        .collect();
    let undocumented: Vec<_> = code.difference(&documented).collect();
    let stale: Vec<_> = documented.difference(&code).collect();
    assert!(
        undocumented.is_empty() && stale.is_empty(),
        "routes missing from docs/openapi.json: {undocumented:?}; documented but not served: {stale:?}"
    );
}

#[test]
fn route_parser() {
    let src = r#".route("/a", get(x)).route(
            "/b/{id}/{*path}",
            get(y),
        )"#;
    assert_eq!(routes_in(src), ["/a", "/b/{id}/{path}"]);
}
