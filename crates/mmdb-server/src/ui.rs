//! The embedded web UI: static files from the repository's `web/` folder,
//! compiled into the binary so `mmdb serve` ships a browser client with no
//! extra deployment step. Served under `/ui/`; `/` redirects there. The
//! files are public (they contain no data); every API call the UI makes is
//! authenticated like any other client.

use axum::body::Body;
use axum::extract::Path;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::Router;

const INDEX_HTML: &str = include_str!("../../../web/index.html");
const STYLES_CSS: &str = include_str!("../../../web/styles.css");
const APP_JS: &str = include_str!("../../../web/app.js");
const JS_CORE: &str = include_str!("../../../web/js/core.js");
const JS_VIEWS_DATA: &str = include_str!("../../../web/js/views-data.js");
const JS_VIEWS_OPS: &str = include_str!("../../../web/js/views-ops.js");
const VENDOR_CLIENT_JS: &str = include_str!("../../../web/vendor/mmdb-client.js");
const VENDOR_INDEX_JS: &str = include_str!("../../../web/vendor/index.js");
const VENDOR_QUERY_JS: &str = include_str!("../../../web/vendor/query.js");

pub const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; font-src https://fonts.gstatic.com; connect-src 'self'; img-src 'self' data: blob:";

/// Is this request path part of the UI (and therefore exempt from auth)?
pub fn is_ui_path(path: &str) -> bool {
    path == "/" || path == "/ui" || path.starts_with("/ui/")
}

fn asset(body: &'static str, content_type: &'static str) -> Response {
    let mut resp = (StatusCode::OK, Body::from(body)).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    if content_type.starts_with("text/html") {
        h.insert("content-security-policy", HeaderValue::from_static(CSP));
    }
    resp
}

fn index() -> Response {
    asset(INDEX_HTML, "text/html; charset=utf-8")
}

/// Resolve a path under `/ui/` to an embedded file. Unknown paths fall back
/// to the index so hash-routed pages work on reload.
pub fn serve_path(rest: &str) -> Response {
    match rest.trim_start_matches('/') {
        "" | "index.html" => index(),
        "styles.css" => asset(STYLES_CSS, "text/css; charset=utf-8"),
        "app.js" => asset(APP_JS, "application/javascript; charset=utf-8"),
        "js/core.js" => asset(JS_CORE, "application/javascript; charset=utf-8"),
        "js/views-data.js" => asset(JS_VIEWS_DATA, "application/javascript; charset=utf-8"),
        "js/views-ops.js" => asset(JS_VIEWS_OPS, "application/javascript; charset=utf-8"),
        "vendor/mmdb-client.js" => asset(VENDOR_CLIENT_JS, "application/javascript; charset=utf-8"),
        "vendor/index.js" => asset(VENDOR_INDEX_JS, "application/javascript; charset=utf-8"),
        "vendor/query.js" => asset(VENDOR_QUERY_JS, "application/javascript; charset=utf-8"),
        other if other.ends_with(".js") || other.ends_with(".css") || other.ends_with(".map") || other.ends_with(".json") => {
            (StatusCode::NOT_FOUND, "not found").into_response()
        }
        _ => index(),
    }
}

async fn root() -> Response {
    Redirect::to("/ui/").into_response()
}
async fn ui_index() -> Response {
    index()
}
async fn ui_file(Path(rest): Path<String>) -> Response {
    serve_path(&rest)
}

/// Routes for the UI. Merged into the API router when `ServerOptions.ui` is on.
pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new().route("/", get(root)).route("/ui", get(ui_index)).route("/ui/", get(ui_index)).route("/ui/*rest", get(ui_file))
}
