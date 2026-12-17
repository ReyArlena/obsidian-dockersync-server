//! The public side: serves published pages and nothing else.
//!
//! It is built from the path of the shares folder and has no other state, so
//! it cannot reach the database, a token or an encrypted file. It runs on
//! its own port, and can run in its own container with only that folder
//! mounted, read-only.

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, LOCATION, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tower::ServiceExt;
use tower_http::services::ServeFile;
use tower_http::set_header::SetResponseHeaderLayer;

use super::{ASSETS_DIR, LINKS_DIR, META_FILE, Meta, PAGE_FILE, page, valid_asset_name, valid_link, valid_share_id};

/// No scripts, no frames, no forms, nothing loaded from elsewhere but
/// pictures and media the author put in the note. This, not the cleaning the
/// plugin does, is what makes whatever HTML a page holds harmless.
const CONTENT_SECURITY_POLICY_VALUE: &str = "default-src 'none'; img-src 'self' https: data:; media-src 'self' https:; \
     style-src 'self' 'unsafe-inline'; font-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

const FOREVER: &str = "public, max-age=31536000, immutable";

macro_rules! font {
    ($name:literal) => {
        (
            $name,
            include_bytes!(concat!("../../assets/share/fonts/", $name)).as_slice(),
        )
    };
}

const FONTS: [(&str, &[u8]); 10] = [
    font!("geist-cyrillic-ext-wght-normal.woff2"),
    font!("geist-cyrillic-wght-normal.woff2"),
    font!("geist-latin-ext-wght-normal.woff2"),
    font!("geist-latin-wght-normal.woff2"),
    font!("geist-vietnamese-wght-normal.woff2"),
    font!("geist-mono-cyrillic-ext-wght-normal.woff2"),
    font!("geist-mono-cyrillic-wght-normal.woff2"),
    font!("geist-mono-latin-ext-wght-normal.woff2"),
    font!("geist-mono-latin-wght-normal.woff2"),
    font!("geist-mono-vietnamese-wght-normal.woff2"),
];

#[derive(Clone)]
struct Site {
    root: Arc<PathBuf>,
}

/// The share site over the shares folder at `root`.
pub fn router(root: PathBuf) -> Router {
    let header = |name: HeaderName, value: &'static str| {
        SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
    };
    Router::new()
        .route("/", get(not_found))
        .route("/robots.txt", get(robots))
        .route("/_/health", get(|| async { "ok" }))
        .route("/_/style.css", get(style))
        .route("/_/fonts/{name}", get(font))
        .route("/l/{token}", get(link))
        .route("/{id}", get(note))
        .route("/{id}/", get(note_with_slash))
        .route("/{id}/a/{name}", get(asset))
        .fallback(not_found)
        .layer(header(CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY_VALUE))
        .layer(header(X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(header(REFERRER_POLICY, "no-referrer"))
        .layer(header(HeaderName::from_static("x-robots-tag"), "noindex, nofollow"))
        .with_state(Site { root: Arc::new(root) })
}

/// What leads from a path back to the top of the site, so the pages work
/// behind a proxy that serves them under a prefix.
fn to_root(path: &str) -> String {
    "../".repeat(path.matches('/').count().saturating_sub(1))
}

fn html(status: StatusCode, body: String) -> Response {
    let headers = [
        (CONTENT_TYPE, "text/html; charset=utf-8"),
        // Pages change when the note does, so they are always asked for again.
        (CACHE_CONTROL, "no-cache"),
    ];
    (status, headers, body).into_response()
}

fn missing(path: &str, heading: &str, text: &str) -> Response {
    html(StatusCode::NOT_FOUND, page::message(heading, text, &to_root(path)))
}

async fn not_found(uri: Uri) -> Response {
    missing(uri.path(), "Nothing here", "There is no shared note at this address.")
}

async fn robots() -> &'static str {
    "User-agent: *\nDisallow: /\n"
}

async fn style() -> Response {
    let headers = [(CONTENT_TYPE, "text/css; charset=utf-8"), (CACHE_CONTROL, FOREVER)];
    (headers, page::STYLE).into_response()
}

async fn font(uri: Uri, Path(name): Path<String>) -> Response {
    match FONTS.iter().find(|(known, _)| *known == name) {
        Some((_, bytes)) => {
            let headers = [(CONTENT_TYPE, "font/woff2"), (CACHE_CONTROL, "public, max-age=2592000")];
            (headers, *bytes).into_response()
        }
        None => not_found(uri).await,
    }
}

/// Reads a published page. None if there is no such share, or nothing is
/// published in it yet.
async fn read(site: &Site, id: &str) -> Option<(Meta, String)> {
    if !valid_share_id(id) {
        return None;
    }
    let dir = site.root.join(id);
    let meta = tokio::fs::read(dir.join(META_FILE)).await.ok()?;
    let meta: Meta = serde_json::from_slice(&meta).ok()?;
    let fragment = tokio::fs::read_to_string(dir.join(PAGE_FILE)).await.ok()?;
    Some((meta, fragment))
}

async fn note(State(site): State<Site>, uri: Uri, Path(id): Path<String>) -> Response {
    match read(&site, &id).await {
        Some((meta, fragment)) => html(
            StatusCode::OK,
            page::note(&meta.title, &fragment, meta.updated, &to_root(uri.path())),
        ),
        None => missing(
            uri.path(),
            "This note is not shared",
            "It may have been unshared, or the link is not complete.",
        ),
    }
}

async fn note_with_slash(uri: Uri, Path(id): Path<String>) -> Response {
    if !valid_share_id(&id) {
        return not_found(uri).await;
    }
    (StatusCode::PERMANENT_REDIRECT, [(LOCATION, format!("../{id}"))]).into_response()
}

/// A link from one shared note to another. Where it leads is looked up now,
/// so sharing or unsharing the other note fixes every link to it at once.
async fn link(State(site): State<Site>, uri: Uri, Path(token): Path<String>) -> Response {
    let target = async {
        if !valid_link(&token) {
            return None;
        }
        let id = tokio::fs::read_to_string(site.root.join(LINKS_DIR).join(&token))
            .await
            .ok()?;
        let id = id.trim().to_owned();
        // A share with nothing published yet is not shared as far as readers go.
        read(&site, &id).await.map(|_| id)
    };
    match target.await {
        // No fragment in the address, so the browser keeps the one of the link.
        Some(id) => (
            StatusCode::FOUND,
            [(LOCATION, format!("../{id}")), (CACHE_CONTROL, "no-cache".to_owned())],
        )
            .into_response(),
        None => missing(
            uri.path(),
            "This note is not currently shared",
            "The note you came from links to it, but its author has not shared it.",
        ),
    }
}

async fn asset(State(site): State<Site>, Path((id, name)): Path<(String, String)>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    if !valid_share_id(&id) || !valid_asset_name(&name) {
        return missing(&path, "Nothing here", "There is no shared note at this address.");
    }
    let file = site.root.join(&id).join(ASSETS_DIR).join(&name);
    // Answers ranges, which video and audio players ask for.
    let Ok(mut response) = ServeFile::new(file).oneshot(request).await;
    if response.status() == StatusCode::NOT_FOUND {
        return missing(&path, "Nothing here", "There is no shared note at this address.");
    }
    // The name of an asset is the hash of its bytes, so it never changes.
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(FOREVER));
    response.map(Body::new)
}

#[cfg(test)]
mod tests {
    use super::to_root;

    #[test]
    fn paths_back_to_the_top() {
        assert_eq!(to_root("/"), "");
        assert_eq!(to_root("/abc"), "");
        assert_eq!(to_root("/l/abc"), "../");
        assert_eq!(to_root("/abc/a/x.png"), "../../");
    }
}
