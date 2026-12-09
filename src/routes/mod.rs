pub mod search_books;
pub mod shelf_tts;
pub mod sources;

use crate::app::AppState;
use crate::auth::auth_router;
use crate::i18n::{api_error_raw, api_error_response, normalize_locale};
use crate::models::{
    AutoCacheSettingsUpdate, BackupExportSettingsUpdate, BackupImportRequest, LocaleSettingRequest,
    LocaleSettingResponse,
};
use crate::routes::sources::first_q;
use crate::static_web;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use std::convert::Infallible;
use std::fs;
use tower::service_fn;
use tower_http::limit::RequestBodyLimitLayer;

pub fn build_router(state: AppState) -> Router {
    let dav_state = state.clone();
    let dav_service = service_fn(move |req: Request<Body>| {
        let st = dav_state.clone();
        async move {
            let resp = st.webdav.handle_dav(&st.auth, req).await;
            Ok::<Response, Infallible>(resp)
        }
    });

    let core_routes = Router::new()
        .route("/healthz", get(|| async { Json(json!({ "status": "ok" })) }))
        // Locale & Auto-cache
        .route("/api/settings/locale", get(get_locale).put(put_locale))
        .route("/api/auto-cache/settings", get(get_auto_cache_settings).put(put_auto_cache_settings))
        .route("/api/auto-cache/run-now", post(run_auto_cache_now))
        .route("/api/cache/stats", get(get_cache_stats))
        .route("/api/cache/transient", axum::routing::delete(clear_transient_cache))
        // Explore
        .route("/api/explore/sources", get(list_explore_sources))
        .route("/api/explore/categories", get(list_explore_categories))
        .route("/api/explore/books", get(list_explore_books))
        // WebDAV Management API
        .route("/api/webdav/info", get(webdav_info))
        .route("/api/webdav/import", post(webdav_import_backup))
        .route("/api/webdav/export/settings", get(webdav_export_settings).put(put_webdav_export_settings))
        .route("/api/webdav/export", post(webdav_export_now))
        .route("/api/webdav/export/auto", post(webdav_export_auto))
        .merge(sources::router())
        .merge(search_books::router())
        .merge(shelf_tts::router())
        .with_state(state.clone());

    let auth_r = auth_router(state.auth.clone());
    let static_r = static_web::static_router(state.config.static_dir.clone());

    Router::new()
        .merge(core_routes)
        .merge(auth_r)
        .nest_service("/webdav", dav_service)
        .merge(static_r)
        .layer(RequestBodyLimitLayer::new(128 * 1024 * 1024))
}

async fn get_locale(State(st): State<AppState>) -> impl IntoResponse {
    let locale = st.db.get_setting("locale").ok().flatten();
    Json(LocaleSettingResponse { locale })
}

async fn put_locale(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<LocaleSettingRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Some(norm) = normalize_locale(Some(&req.locale)) else {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_locale", "不支持的语言代码", &headers);
    };
    let _ = st.db.set_setting("locale", norm);
    Json(LocaleSettingResponse { locale: Some(norm.to_string()) }).into_response()
}

async fn get_auto_cache_settings(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    Json(st.auto_cache.settings()).into_response()
}

async fn put_auto_cache_settings(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AutoCacheSettingsUpdate>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.auto_cache.update_settings(&req) {
        Ok(cfg) => Json(cfg).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_auto_cache_setting", e),
    }
}

async fn run_auto_cache_now(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    Json(st.auto_cache.tick(true).await).into_response()
}


async fn get_cache_stats(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let (page_bytes, page_quota_bytes, page_count) = st.runner.page_cache.stats();
    let (cover_bytes, cover_quota_bytes, cover_count) = st.cover_cache.stats();
    let img = st.image_cache.stats();
    let aud = st.audio_cache.stats();
    let book_content_bytes = st.db.sum_book_content_bytes().unwrap_or(0).max(0) as u64;
    let total_bytes = page_bytes + cover_bytes + img.disk_bytes.max(0) as u64 + aud.disk_bytes.max(0) as u64 + book_content_bytes;
    let total_quota_bytes = page_quota_bytes + cover_quota_bytes + img.quota_bytes.max(0) as u64 + aud.quota_bytes.max(0) as u64;
    Json(json!({
        "pageBytes": page_bytes,
        "pageQuotaBytes": page_quota_bytes,
        "pageCount": page_count,
        "coverBytes": cover_bytes,
        "coverQuotaBytes": cover_quota_bytes,
        "coverCount": cover_count,
        "mangaBytes": img.disk_bytes,
        "mangaQuotaBytes": img.quota_bytes,
        "audioBytes": aud.disk_bytes,
        "audioQuotaBytes": aud.quota_bytes,
        "bookContentBytes": book_content_bytes,
        "totalBytes": total_bytes,
        "totalQuotaBytes": total_quota_bytes,
    })).into_response()
}

async fn clear_transient_cache(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let pages_removed = st.runner.page_cache.clear_all();
    let covers_removed = st.cover_cache.clear_proxy_cache();
    Json(json!({
        "ok": true,
        "pagesRemoved": pages_removed,
        "coversRemoved": covers_removed,
    })).into_response()
}

async fn list_explore_sources(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    match st.db.list_explore_sources() {
        Ok(list) => Json(list).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn list_explore_categories(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let Some(sid) = first_q(&uri, "sourceId").filter(|s| !s.trim().is_empty()) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "source_id_required", "缺少 sourceId");
    };
    let Ok(Some(src)) = st.db.get_source(&sid) else {
        return api_error_raw(StatusCode::NOT_FOUND, "source_not_found", "书源不存在");
    };
    match st.runner.explore_categories(&src.json).await {
        Ok(cats) => Json(cats).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "explore_categories_failed", e.0),
    }
}

async fn list_explore_books(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let (Some(sid), Some(url)) = (first_q(&uri, "sourceId"), first_q(&uri, "url")) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "params_missing", "缺少 sourceId 或 url");
    };
    let page = first_q(&uri, "page").and_then(|s| s.parse::<i32>().ok()).unwrap_or(1);
    let Ok(Some(src)) = st.db.get_source(&sid) else {
        return api_error_raw(StatusCode::NOT_FOUND, "source_not_found", "书源不存在");
    };
    match st.runner.explore_books(&src.json, &url, page).await {
        Ok(books) => Json(books).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "explore_books_failed", e.0),
    }
}

// ==================== WebDAV Management API ====================

async fn webdav_info(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_webdav_auth(&headers, false) { return r; }
    let path = first_q(&uri, "path");
    match st.webdav.info(path.as_deref()) {
        Ok(info) => Json(info).into_response(),
        Err(e) if e.contains("不存在") => api_error_raw(StatusCode::NOT_FOUND, "not_found", e),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_path", e),
    }
}

async fn webdav_import_backup(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<BackupImportRequest>,
) -> Response {
    if let Err(r) = st.auth.require_webdav_auth(&headers, true) { return r; }
    let target = match st.webdav.resolve(&req.path) {
        Ok(p) => p,
        Err(_) => return StatusCode::FORBIDDEN.into_response(),
    };
    if !target.is_file() {
        return api_error_response(StatusCode::NOT_FOUND, "invalid_backup", "备份文件不存在", &headers);
    }
    let Ok(bytes) = fs::read(&target) else {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_backup", "无法读取备份文件", &headers);
    };
    match st.backup.import_zip_bytes(&bytes) {
        Ok(summary) => Json(summary).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_backup", e),
    }
}

async fn webdav_export_settings(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_webdav_auth(&headers, false) { return r; }
    Json(st.backup.export_settings()).into_response()
}

async fn put_webdav_export_settings(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<BackupExportSettingsUpdate>,
) -> Response {
    if let Err(r) = st.auth.require_webdav_auth(&headers, true) { return r; }
    match st.backup.update_export_settings(&req) {
        Ok(cfg) => Json(cfg).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_export_setting", e),
    }
}

async fn webdav_export_now(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_webdav_auth(&headers, true) { return r; }
    match st.backup.export_to_webdav() {
        Ok(res) => Json(res).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "backup_export_failed", e),
    }
}

async fn webdav_export_auto(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_webdav_auth(&headers, true) { return r; }
    let trigger = first_q(&uri, "trigger").unwrap_or_default();
    Json(st.backup.export_auto(&trigger)).into_response()
}
