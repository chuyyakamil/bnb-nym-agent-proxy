//! Static files of the built dashboard.

use std::path::{Component, Path, PathBuf};

use axum::response::{IntoResponse, Response};
use http::{header, HeaderName, StatusCode};

const HEADERS: [(HeaderName, &str); 5] = [
    (
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; \
         img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; \
         frame-ancestors 'none'",
    ),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::X_FRAME_OPTIONS, "DENY"),
    (header::REFERRER_POLICY, "no-referrer"),
    (header::CACHE_CONTROL, "no-cache"),
];

pub async fn serve(dir: &Path, path: &str) -> Response {
    let Ok(root) = tokio::fs::canonicalize(dir).await else {
        return not_built();
    };
    let wanted = match path {
        "/" => "index.html",
        p => p.trim_start_matches('/'),
    };
    let body = match resolve(&root, wanted).await {
        Some(file) => tokio::fs::read(&file).await.ok().map(|b| (mime(&file), b)),
        None => None,
    };
    match body {
        Some((mime, body)) => (HEADERS, [(header::CONTENT_TYPE, mime)], body).into_response(),
        None if path == "/" => not_built(),
        None => (StatusCode::NOT_FOUND, HEADERS, "not found\n").into_response(),
    }
}

fn not_built() -> Response {
    let text = "The console is not built. Run `npm run build` in dashboard/ or set \
                console_dir in the config. The API under /api and /rpc works without it.\n";
    (StatusCode::NOT_FOUND, HEADERS, text).into_response()
}

/// The path is matched as sent, without percent-decoding; no built file needs it.
async fn resolve(root: &Path, wanted: &str) -> Option<PathBuf> {
    let plain = !wanted.contains(['%', '\\', '\0'])
        && Path::new(wanted).components().all(|c| match c {
            Component::Normal(name) => !name.as_encoded_bytes().starts_with(b"."),
            _ => false,
        });
    if !plain {
        return None;
    }
    // Resolves symlinks, which could lead out of the directory.
    let file = tokio::fs::canonicalize(root.join(wanted)).await.ok()?;
    let is_file = tokio::fs::metadata(&file).await.ok()?.is_file();
    (is_file && file.starts_with(root)).then_some(file)
}

fn mime(file: &Path) -> &'static str {
    match file.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
