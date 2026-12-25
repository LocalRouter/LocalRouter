//! The browser UI: the same frontend the desktop app shows.

use std::borrow::Cow;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{header, StatusCode, Uri};
use axum::response::{IntoResponse, Redirect, Response};

use super::ControlApi;

pub(super) fn open() -> Redirect {
    Redirect::temporary(&format!("{PATH}/"))
}

pub struct UiFile {
    pub bytes: Cow<'static, [u8]>,
    pub mime: String,
}

/// The files of the built frontend.
pub trait UiAssets: Send + Sync {
    /// `path` is relative, such as `index.html`.
    fn get(&self, path: &str) -> Option<UiFile>;
}

/// The desktop app's policy, with this server as the only peer. The page shows
/// approval requests in frames of itself.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; img-src 'self' data: blob:; \
     media-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; font-src 'self' data:; \
     script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; frame-ancestors 'self'; \
     base-uri 'none'; form-action 'none'";

/// Where the browser UI is. Its files refer to each other relatively.
pub(super) const PATH: &str = "/control";

pub(super) async fn serve(State(api): State<Arc<ControlApi>>, uri: Uri) -> Response {
    let Some(assets) = &api.options.ui else {
        return (
            StatusCode::NOT_FOUND,
            "This is the control address of a LocalRouter server. \
             Connect to it from the LocalRouter app.\n",
        )
            .into_response();
    };
    let path = uri.path().strip_prefix(PATH).unwrap_or_default();
    let path = path.trim_start_matches('/');
    if path.is_empty() && !uri.path().ends_with('/') {
        return open().into_response();
    }
    let path = if path.is_empty() { "index.html" } else { path };
    let Some(file) = assets.get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // Vite puts a content hash into the names of everything in `assets/`.
    let caching = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [
            (header::CONTENT_TYPE, file.mime.as_str()),
            (header::CACHE_CONTROL, caching),
            (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        file.bytes,
    )
        .into_response()
}
