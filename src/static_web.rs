use axum::body::Body;
use axum::extract::Path as AxumPath;
use axum::http::{header, HeaderValue, Response, StatusCode};
use axum::response::{IntoResponse, Redirect};
use axum::routing::get;
use axum::Router;
use rust_embed::Embed;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Embed)]
#[folder = "web/dist"]
struct WebDistAssets;

#[derive(Embed)]
#[folder = "assets/simple"]
struct SimpleWebAssets;

#[derive(Clone, Default)]
pub struct StaticConfig {
    pub external_dir: Option<PathBuf>,
}

pub fn static_router<S: Clone + Send + Sync + 'static>(external_dir: Option<PathBuf>) -> Router<S> {
    let cfg = Arc::new(StaticConfig { external_dir });

    let c_index = cfg.clone();
    let c_sw = cfg.clone();
    let c_reg = cfg.clone();
    let c_man = cfg.clone();
    let c_asset = cfg.clone();
    let c_fallback = cfg.clone();

    Router::new()
        .route("/kindle", get(|| async { Redirect::temporary("/simple/") }))
        .route("/kindle/", get(|| async { Redirect::temporary("/simple/") }))
        .route("/simple", get(|| async { Redirect::temporary("/simple/") }))
        .route("/simple/", get(|| async { serve_simple("index.html") }))
        .route("/simple/{*path}", get(|AxumPath(path): AxumPath<String>| async move {
            serve_simple(&path)
        }))
        .route("/", get({
            let c = c_index.clone();
            move || async move { serve_web_no_cache(&c, "index.html", "text/html; charset=utf-8") }
        }))
        .route("/index.html", get({
            let c = c_index;
            move || async move { serve_web_no_cache(&c, "index.html", "text/html; charset=utf-8") }
        }))
        .route("/sw.js", get(move || async move {
            let mut resp = serve_web_no_cache(&c_sw, "sw.js", "application/javascript; charset=utf-8");
            resp.headers_mut().insert("Service-Worker-Allowed", HeaderValue::from_static("/"));
            resp
        }))
        .route("/registerSW.js", get(move || async move {
            serve_web_no_cache(&c_reg, "registerSW.js", "application/javascript; charset=utf-8")
        }))
        .route("/manifest.webmanifest", get({
            let c = c_man.clone();
            move || async move { serve_web_no_cache(&c, "manifest.webmanifest", "application/manifest+json") }
        }))
        .route("/manifest.json", get(move || async move {
            serve_web_no_cache(&c_man, "manifest.webmanifest", "application/manifest+json")
        }))
        .route("/assets/{*path}", get(move |AxumPath(path): AxumPath<String>| async move {
            serve_web_asset(&c_asset, &format!("assets/{path}"), true)
        }))
        .fallback(get(move |uri: axum::http::Uri| async move {
            let trimmed = uri.path().trim_start_matches('/');
            if !trimmed.is_empty() && !trimmed.starts_with("api/") && !trimmed.starts_with("webdav/") {
                if let Some(resp) = try_serve_web_asset(&c_fallback, trimmed, false) {
                    return resp;
                }
            }
            if trimmed.starts_with("api/") || trimmed.starts_with("webdav/") {
                return StatusCode::NOT_FOUND.into_response();
            }
            serve_web_no_cache(&c_fallback, "index.html", "text/html; charset=utf-8")
        }))
}

fn serve_simple(path: &str) -> Response<Body> {
    let clean = path.trim_start_matches('/');
    let key = if clean.is_empty() { "index.html" } else { clean };
    match SimpleWebAssets::get(key) {
        Some(file) => {
            let mime = mime_guess::from_path(key).first_or_octet_stream();
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime.as_ref())
                .body(Body::from(file.data.into_owned()))
                .unwrap()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn read_web_bytes(cfg: &StaticConfig, rel: &str) -> Option<Vec<u8>> {
    if let Some(dir) = &cfg.external_dir {
        let candidate = dir.join(rel);
        if candidate.is_file() {
            if let Ok(bytes) = std::fs::read(&candidate) {
                return Some(bytes);
            }
        }
    }
    WebDistAssets::get(rel).map(|f| f.data.into_owned())
}

fn serve_web_no_cache(cfg: &StaticConfig, rel: &str, content_type: &str) -> Response<Body> {
    match read_web_bytes(cfg, rel) {
        Some(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::CACHE_CONTROL, "no-cache, no-store, must-revalidate")
            .header(header::PRAGMA, "no-cache")
            .header(header::EXPIRES, "0")
            .body(Body::from(bytes))
            .unwrap(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn try_serve_web_asset(cfg: &StaticConfig, rel: &str, immutable: bool) -> Option<Response<Body>> {
    let bytes = read_web_bytes(cfg, rel)?;
    let mime = mime_guess::from_path(rel).first_or_octet_stream();
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime.as_ref());
    if immutable {
        builder = builder.header(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }
    Some(builder.body(Body::from(bytes)).unwrap())
}

fn serve_web_asset(cfg: &StaticConfig, rel: &str, immutable: bool) -> Response<Body> {
    try_serve_web_asset(cfg, rel, immutable).unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
}
