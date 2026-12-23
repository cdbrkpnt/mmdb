//! Serves the generated documentation site embedded at build time from
//! `web/docs/` (see build.rs) under `/docs/`.

use axum::body::Body;
use axum::extract::Path;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::Router;

include!(concat!(env!("OUT_DIR"), "/docs_assets.rs"));

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

pub fn lookup(path: &str) -> Option<(&'static str, &'static [u8])> {
    let p = path.trim_start_matches('/');
    let candidates = [p.to_string(), format!("{p}/index.html"), format!("{}index.html", if p.is_empty() { "" } else { p })];
    for c in candidates {
        let c = c.trim_start_matches('/');
        if let Some((_, bytes)) = DOCS_ASSETS.iter().find(|(name, _)| *name == c) {
            return Some((content_type(c), bytes));
        }
    }
    None
}

async fn docs_root() -> Response {
    serve("index.html")
}

async fn docs_file(Path(rest): Path<String>) -> Response {
    serve(&rest)
}

fn serve(path: &str) -> Response {
    match lookup(path) {
        Some((ct, bytes)) => {
            ([(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, "no-cache"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")], Body::from(bytes)).into_response()
        }
        None if DOCS_ASSETS.is_empty() => {
            (StatusCode::NOT_FOUND, "documentation site not built into this binary (run scripts/build-docs.mjs and rebuild)").into_response()
        }
        None => (StatusCode::NOT_FOUND, "no such documentation page").into_response(),
    }
}

async fn docs_redirect() -> Redirect {
    Redirect::permanent("/docs/")
}

pub(crate) fn routes() -> Router<crate::AppState> {
    Router::new().route("/docs", get(docs_redirect)).route("/docs/", get(docs_root)).route("/docs/*rest", get(docs_file))
}
