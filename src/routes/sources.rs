use crate::app::AppState;
use crate::content_processor;
use crate::db::DbError;
use crate::i18n::{api_error_raw, api_error_response};
use crate::js_sandbox::JsExecutionContext;
use crate::models::{
    BatchReplaceRuleRequest, BatchSourceRequest, ImportRequest, LocalSourcePreviewRequest,
    NetworkImportCommitRequest, NetworkImportPreviewRequest, OnlineImportRequest, ReplaceRule,
    ReplaceRuleGroupMutationResponse, ReplaceRuleGroupRenameRequest, ReplaceRulePreviewRequest,
    ReplaceRulePreviewResponse, ReplaceRuleToggleRequest, RssSourceImportRequest,
    RssSourceWriteRequest, SourceBrowserCookieResponse, SourceBrowserInlineRequest,
    SourceBrowserInlineResponse, SourceBrowserResultRequest, SourceBrowserResultResponse,
    SourceBrowserSessionRequest, SourceBrowserSessionResponse, SourceGroupMutationResponse,
    SourceGroupRenameRequest, SourceHealthCheckItem, SourceHealthCheckRequest,
    SourceHealthCheckResponse, SourceLoginActionRequest, SourceLoginCookieResponse,
    SourceLoginCookieUpdateRequest, SourceLoginHeaderUpdateRequest, SourceLoginInfoUpdateRequest,
    SourceLoginUiResponse, SourceWriteRequest, SubscriptionSyncedRequest, SubscriptionWriteRequest,
    SOURCE_GROUP_UNGROUPED,
};
use crate::network_security;
use crate::services::webview_proxy::normalize_settings_result;
use crate::source_codec;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::header::{ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, options, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::time::{Duration, Instant};

pub fn multi_query(uri: &Uri) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    if let Some(q) = uri.query() {
        for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
            map.entry(k.into_owned()).or_default().push(v.into_owned());
        }
    }
    map
}

pub fn first_q(uri: &Uri, key: &str) -> Option<String> {
    multi_query(uri).remove(key).and_then(|mut v| v.drain(..).next())
}

pub fn router() -> Router<AppState> {
    Router::new()
        // Sources CRUD, picker, batch, health, export, import
        .route("/api/sources", get(list_sources))
        .route("/api/sources/picker", get(search_source_picker))
        .route("/api/sources/batch", post(batch_sources))
        .route("/api/sources/health-check", post(health_check_sources))
        .route("/api/sources/export", get(export_sources))
        .route("/api/sources/import", post(import_sources))
        .route("/api/sources/import-url/preview", post(preview_url_import))
        .route("/api/sources/import-json/preview", post(preview_json_import))
        .route("/api/sources/import-url/commit", post(commit_url_import))
        .route("/api/sources/{id}", get(get_source).put(put_source).delete(delete_source))
        .route("/api/sources/{id}/validate", post(validate_source))
        .route("/api/sources/{id}/debug", get(debug_source_sse))
        // Source login
        .route("/api/sources/{id}/login-ui", get(get_login_ui))
        .route("/api/sources/{id}/login-info", post(post_login_info).delete(delete_login_info))
        .route("/api/sources/{id}/login-state", delete(delete_login_state))
        .route("/api/sources/{id}/login-header", post(post_login_header).delete(delete_login_header))
        .route("/api/sources/{id}/login-cookie", options(options_login_cookie).post(post_login_cookie))
        .route("/api/sources/{id}/login-action", post(post_login_action))
        .route("/api/sources/{id}/login-check", get(get_login_check))
        // Built-in browser proxy
        .route("/api/sources/{id}/browser/session", post(create_browser_session).delete(delete_browser_session))
        .route("/api/sources/{id}/browser/cookies", get(get_browser_cookies))
        .route("/api/sources/{id}/browser/inline", post(register_browser_inline))
        .route("/api/sources/{id}/browser/result", post(save_browser_result))
        .route("/api/sources/{id}/browser/page", get(browser_page))
        .route("/api/sources/{id}/browser/res", get(browser_res))
        .route("/api/sources/{id}/browser/submit", get(browser_submit_get).post(browser_submit_post))
        .route("/api/sources/{id}/browser/js-cookie", options(options_login_cookie).post(browser_js_cookie))
        // Source groups
        .route("/api/source-groups", get(list_source_groups).delete(clear_source_group))
        .route("/api/source-groups/rename", put(rename_source_group))
        // Subscriptions, online-import & RSS sources
        .route("/api/subscriptions", get(list_subscriptions).post(save_subscription))
        .route("/api/subscriptions/update", post(update_all_subscriptions))
        .route("/api/subscriptions/{id}", delete(delete_subscription))
        .route("/api/subscriptions/{id}/synced", post(mark_subscription_synced))
        .route("/api/subscriptions/{id}/update", post(update_one_subscription))
        .route("/api/online-import", post(online_import))
        .route("/api/rss-sources", get(list_rss_sources).put(toggle_rss_source).delete(delete_rss_source))
        .route("/api/rss-sources/import", post(import_rss_sources))
        // Replace rules & groups
        .route("/api/replace-rules", get(list_replace_rules).post(create_replace_rule))
        .route("/api/replace-rules/delete-batch", post(delete_replace_rules_batch))
        .route("/api/replace-rules/toggle", post(toggle_replace_rules))
        .route("/api/replace-rules/batch", post(batch_replace_rules))
        .route("/api/replace-rules/export", get(export_replace_rules))
        .route("/api/replace-rules/import", post(import_replace_rules))
        .route("/api/replace-rules/preview", post(preview_replace_rule))
        .route("/api/replace-rules/{id}", get(get_replace_rule).put(put_replace_rule).delete(delete_replace_rule))
        .route("/api/replace-rule-groups", get(list_replace_rule_groups).delete(clear_replace_rule_group))
        .route("/api/replace-rule-groups/rename", put(rename_replace_rule_group))
}

// ==================== Book Sources ====================

async fn list_sources(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let q = first_q(&uri, "q");
    match st.db.list_sources(q.as_deref()) {
        Ok(list) => Json(list).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn search_source_picker(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let mq = multi_query(&uri);
    let q = mq.get("q").and_then(|v| v.first()).map(String::as_str);
    let groups = mq.get("group").cloned().unwrap_or_default();
    match st.db.search_source_picker(q, &groups) {
        Ok(res) => Json(res).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn batch_sources(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BatchSourceRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if req.ids.is_empty() {
        return api_error_response(StatusCode::BAD_REQUEST, "empty_selection", "请先选择需要操作的书源", &headers);
    }
    match st.db.batch_update_sources(&req.ids, &req.action, req.group.as_deref()) {
        Ok(res) => Json(res).into_response(),
        Err(DbError::Invalid(m)) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_action", m),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "batch_failed", e.to_string()),
    }
}

async fn health_check_sources(
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<SourceHealthCheckRequest>>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let timeout_ms = req.timeout_ms.clamp(1000, 10_000) as u64;
    let all = st.db.list_sources(None).unwrap_or_default();
    let targets: Vec<_> = match req.ids.as_ref().filter(|v| !v.is_empty()) {
        Some(ids) => all.into_iter().filter(|s| ids.contains(&s.id)).collect(),
        None => all,
    };
    let start_all = Instant::now();
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(timeout_ms))
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .unwrap();
    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(12));
    let futs = targets.into_iter().map(|src| {
        let client = client.clone();
        let sem = sem.clone();
        async move {
            let _p = sem.acquire().await.ok();
            let t0 = Instant::now();
            let base = src.url.split("##").next().unwrap_or(&src.url).split('#').next().unwrap_or(&src.url).trim();
            if let Err(err) = network_security::resolve_and_validate_safe_http_target(base, "书源") {
                return SourceHealthCheckItem {
                    id: src.id,
                    name: src.name,
                    ok: false,
                    latency_ms: t0.elapsed().as_millis() as i64,
                    status_code: 0,
                    status_category: "blocked".into(),
                    error: Some(err),
                };
            }
            match client.get(base).header(reqwest::header::USER_AGENT, "LegadoServer/0.1").send().await {
                Ok(resp) => {
                    let ms = t0.elapsed().as_millis() as i64;
                    let code = resp.status().as_u16() as i32;
                    let ok = code < 500;
                    let cat = if !ok { "failed" } else if ms > 2500 { "slow" } else { "valid" };
                    SourceHealthCheckItem {
                        id: src.id,
                        name: src.name,
                        ok,
                        latency_ms: ms,
                        status_code: code,
                        status_category: cat.into(),
                        error: if ok { None } else { Some(format!("HTTP {code}")) },
                    }
                }
                Err(e) => SourceHealthCheckItem {
                    id: src.id,
                    name: src.name,
                    ok: false,
                    latency_ms: t0.elapsed().as_millis() as i64,
                    status_code: 0,
                    status_category: "failed".into(),
                    error: Some(e.to_string()),
                },
            }
        }
    });
    let results = futures::future::join_all(futs).await;
    let total = results.len() as i32;
    let success_count = results.iter().filter(|r| r.status_category == "valid").count() as i32;
    let slow_count = results.iter().filter(|r| r.status_category == "slow").count() as i32;
    let failed_count = total - success_count - slow_count;
    Json(SourceHealthCheckResponse {
        total,
        success_count,
        slow_count,
        failed_count,
        duration_ms: start_all.elapsed().as_millis() as i64,
        results,
    })
    .into_response()
}

async fn export_sources(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let ids = multi_query(&uri).remove("id");
    match st.db.export_sources(ids.as_deref()) {
        Ok(list) => Json(list).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn import_sources(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<ImportRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.import_sources(&req.sources, req.overwrite, false) {
        Ok(res) => Json(res).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_source", e.to_string()),
    }
}

async fn preview_url_import(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<NetworkImportPreviewRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.imports.preview_url(&req.url).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, e.code, e.message),
    }
}

async fn preview_json_import(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<LocalSourcePreviewRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.imports.preview_local(&req.content, &req.label) {
        Ok(res) => Json(res).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, e.code, e.message),
    }
}

async fn commit_url_import(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<NetworkImportCommitRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.imports.commit(&req.token, &req.selected, req.group.as_deref()) {
        Ok(res) => Json(res).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, e.code, e.message),
    }
}

async fn get_source(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    match st.db.get_source(&id) {
        Ok(Some(rec)) => Json(rec).into_response(),
        Ok(None) => api_error_response(StatusCode::NOT_FOUND, "not_found", "书源不存在", &headers),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn put_source(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<SourceWriteRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let mut parsed = match source_codec::parse_source(&req.json, true) {
        Ok(p) => p,
        Err(e) => return api_error_raw(StatusCode::BAD_REQUEST, "invalid_source", e),
    };
    if !id.trim().is_empty() {
        parsed.id = id;
    }
    match st.db.save_source(&parsed, req.version) {
        Ok(rec) => {
            st.runner.page_cache.invalidate_source(&rec.id);
            Json(rec).into_response()
        }
        Err(DbError::VersionConflict) => api_error_raw(StatusCode::CONFLICT, "version_conflict", "书源版本冲突，请刷新后重试"),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_source", e.to_string()),
    }
}

async fn delete_source(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.delete_source(&id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => api_error_response(StatusCode::NOT_FOUND, "not_found", "书源不存在", &headers),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn validate_source(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Ok(Some(rec)) = st.db.get_source(&id) else {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "书源不存在", &headers);
    };
    Json(source_codec::validate_source_json(&rec.json)).into_response()
}

async fn debug_source_sse(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    uri: Uri,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let Ok(Some(rec)) = st.db.get_source(&id) else {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "书源不存在", &headers);
    };
    let keyword = first_q(&uri, "keyword").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "测试".into());
    let runner = st.runner.clone();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Result<Event, Infallible>>();
    tokio::spawn(async move {
        let _ = tx.send(Ok(Event::default().event("start").data(serde_json::to_string(&format!("开始调试 {}", rec.id)).unwrap())));
        let val = source_codec::validate_source_json(&rec.json);
        if !val.valid {
            let _ = tx.send(Ok(Event::default().event("error").data(serde_json::to_string(&val.errors.join("; ")).unwrap())));
        } else {
            match runner.search(&rec.json, &keyword).await {
                Ok(items) => {
                    let _ = tx.send(Ok(Event::default().event("result").data(serde_json::to_string(&format!("搜索完成：{} 项", items.len())).unwrap())));
                }
                Err(e) => {
                    let _ = tx.send(Ok(Event::default().event("error").data(serde_json::to_string(&e.0).unwrap())));
                }
            }
        }
    });
    let stream = tokio_stream::wrappers::UnboundedReceiverStream::new(rx);
    let mut resp = Sse::new(stream).keep_alive(KeepAlive::default()).into_response();
    resp.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

// ==================== Source Login ====================

async fn get_login_ui(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let Ok(Some(rec)) = st.db.get_source(&id) else {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "书源不存在", &headers);
    };
    let (ui, login_url) = st.runner.parse_login_ui(&rec.json, &rec.id);
    let login_state = st.db.get_source_login_state(&rec.id).unwrap_or_default();
    let name = st.db.get_source_name(&rec.id).ok().flatten().unwrap_or_else(|| rec.id.clone());
    let has_login = !ui.is_empty() || login_url.is_some();
    let (logged_in, login_updated_at, cookie_count) = st.db.get_source_login_status(&rec.id);
    let login_expired = if login_state.login_expired { Some(true) } else { None };
    Json(SourceLoginUiResponse {
        source_id: rec.id,
        source_name: name,
        has_login,
        login_ui: ui,
        login_url,
        login_info: login_state.login_info,
        login_header: login_state.login_header,
        source_variable: login_state.source_variable,
        logged_in,
        login_updated_at,
        cookie_count,
        login_expired,
    })
    .into_response()
}

async fn post_login_info(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<SourceLoginInfoUpdateRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let _ = st.db.save_source_login_info(&id, req.login_info);
    st.runner.page_cache.invalidate_source(&id);
    if let Some(h) = req.login_header {
        let _ = st.db.save_source_login_header(&id, Some(h));
    }
    if let Some(v) = req.source_variable {
        let _ = st.db.save_source_variable(&id, Some(v));
    }
    Json(json!({ "ok": true })).into_response()
}

async fn delete_login_info(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let _ = st.db.remove_source_login_info(&id);
    st.runner.page_cache.invalidate_source(&id);
    Json(json!({ "ok": true })).into_response()
}

async fn delete_login_state(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Ok(Some(_rec)) = st.db.get_source(&id) else {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "书源不存在", &headers);
    };
    let _ = st.db.clear_source_login_state(&id);
    st.runner.page_cache.invalidate_source(&id);
    Json(json!({ "ok": true })).into_response()
}

async fn post_login_header(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<SourceLoginHeaderUpdateRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let _ = st.db.save_source_login_header(&id, req.login_header);
    st.runner.page_cache.invalidate_source(&id);
    Json(json!({ "ok": true })).into_response()
}

async fn delete_login_header(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let _ = st.db.save_source_login_header(&id, None);
    st.runner.page_cache.invalidate_source(&id);
    Json(json!({ "ok": true })).into_response()
}

async fn options_login_cookie() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(ACCESS_CONTROL_ALLOW_METHODS, "POST, OPTIONS")
        .header(ACCESS_CONTROL_ALLOW_HEADERS, "Content-Type, X-CSRF-Token, Authorization")
        .body(Body::empty())
        .unwrap()
}

async fn post_login_cookie(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SourceLoginCookieUpdateRequest>,
) -> Response {
    let target_url = req.url.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&id);
    let count = st.db.set_source_cookie(&id, target_url, &req.cookie).unwrap_or(0) as i32;
    if count > 0 {
        let _ = st.db.clear_source_login_expired(&id);
    }
    st.runner.page_cache.invalidate_source(&id);
    let mut resp = Json(SourceLoginCookieResponse {
        ok: true,
        message: Some("Cookie 同步成功".into()),
        count,
    })
    .into_response();
    resp.headers_mut().insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    resp
}

async fn post_login_action(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<SourceLoginActionRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Ok(Some(rec)) = st.db.get_source(&id) else {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "书源不存在", &headers);
    };
    let runner = st.runner.clone();
    let res = tokio::task::spawn_blocking(move || {
        runner.execute_login_action(&rec.json, &rec.id, &req.action, req.login_data, req.is_long_click)
    })
    .await
    .unwrap();
    Json(res).into_response()
}

async fn get_login_check(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let Ok(Some(rec)) = st.db.get_source(&id) else {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "书源不存在", &headers);
    };
    let runner = st.runner.clone();
    let res = tokio::task::spawn_blocking(move || runner.check_login_status(&rec.json, &rec.id))
        .await
        .unwrap();
    Json(res).into_response()
}

// ==================== WebView Proxy ====================

fn resolve_source_or_rss_payload(st: &AppState, id: &str) -> Option<(String, Option<String>)> {
    if let Some(rss_id) = id.strip_prefix("rss::") {
        let payload = st.db.get_rss_source_payload(rss_id).ok().flatten()?;
        let sort_url = serde_json::from_str::<Value>(&payload)
            .ok()
            .and_then(|v| v.get("sortUrl").and_then(Value::as_str).map(String::from));
        let open = source_codec::rss_open_url(rss_id, sort_url.as_deref());
        return Some((payload, open));
    }
    let rec = st.db.get_source(id).ok().flatten()?;
    let login_url = serde_json::from_str::<Value>(&rec.json)
        .ok()
        .and_then(|v| v.get("loginUrl").and_then(Value::as_str).map(String::from))
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"));
    let home = rec.id.split("##").next().unwrap_or(&rec.id).split('#').next().unwrap_or(&rec.id).trim();
    let fallback = if home.starts_with("http://") || home.starts_with("https://") {
        Some(home.to_string())
    } else {
        None
    };
    Some((rec.json, login_url.or(fallback)))
}

async fn create_browser_session(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<SourceBrowserSessionRequest>>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Some((payload, default_url)) = resolve_source_or_rss_payload(&st, &id) else {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "书源不存在", &headers);
    };
    let req_url = body.and_then(|Json(r)| r.url).filter(|s| !s.trim().is_empty());
    let inline_only = req_url.as_deref().map(|u| u.starts_with("data:")).unwrap_or(false);
    let start_url = if inline_only {
        String::new()
    } else {
        match req_url.or(default_url) {
            Some(u) => u,
            None => return api_error_raw(StatusCode::BAD_REQUEST, "no_login_url", "缺少可用的登录页面地址"),
        }
    };
    let token = st.webview.issue_ticket(&id, &payload, if start_url.is_empty() { None } else { Some(&start_url) });
    Json(SourceBrowserSessionResponse {
        token,
        start_url,
        expires_in_seconds: 1800,
        inline_only,
    })
    .into_response()
}

async fn delete_browser_session(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(_id): Path<String>,
    uri: Uri,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if let Some(t) = first_q(&uri, "t") {
        st.webview.revoke_ticket(&t);
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn get_browser_cookies(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let jar = st.db.get_source_login_state(&id).map(|s| s.cookie_jar).unwrap_or_default();
    let domains: Vec<String> = jar.keys().cloned().collect();
    let count = jar.len() as i32;
    Json(SourceBrowserCookieResponse {
        count,
        domains,
        cookies: jar,
    })
    .into_response()
}

async fn register_browser_inline(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<SourceBrowserInlineRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.webview.register_inline_page(&id, &req.token, &req.url) {
        Ok(key) => Json(SourceBrowserInlineResponse { key }).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "inline_page_failed", e),
    }
}

async fn save_browser_result(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<SourceBrowserResultRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if st.webview.resolve_ticket(&req.token, &id).is_none() {
        return api_error_response(StatusCode::BAD_REQUEST, "browser_session_expired", "内置浏览器会话已失效", &headers);
    }
    let norm = match normalize_settings_result(&req.settings) {
        Ok(v) => v,
        Err(e) => return api_error_raw(StatusCode::BAD_REQUEST, "invalid_settings_result", e),
    };
    let keys = norm.as_object().map(|m| m.len() as i32).unwrap_or(0);
    let _ = st.db.save_source_variable(&id, Some(norm.to_string()));
    Json(SourceBrowserResultResponse { saved: true, keys }).into_response()
}

fn proxy_prefix_for(id: &str) -> String {
    let enc: String = url::form_urlencoded::byte_serialize(id.as_bytes()).collect();
    format!("/api/sources/{enc}/browser")
}

fn build_proxied_http_response(res: Result<crate::services::webview_proxy::ProxiedResponse, String>) -> Response {
    match res {
        Ok(pr) => {
            let mut b = Response::builder()
                .status(StatusCode::from_u16(pr.status).unwrap_or(StatusCode::OK))
                .header(CONTENT_TYPE, pr.content_type)
                .header(ACCESS_CONTROL_ALLOW_ORIGIN, "*");
            for (k, v) in pr.cache_headers {
                if let (Ok(hn), Ok(hv)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(&v)) {
                    b = b.header(hn, hv);
                }
            }
            b.body(Body::from(pr.body)).unwrap()
        }
        Err(e) => Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .header(CONTENT_TYPE, "text/html; charset=utf-8")
            .header(ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .body(Body::from(format!("<!doctype html><html><body><h3>内置浏览器代理错误</h3><p>{e}</p></body></html>")))
            .unwrap(),
    }
}

async fn browser_page(State(st): State<AppState>, Path(id): Path<String>, uri: Uri) -> Response {
    let Some(t) = first_q(&uri, "t") else {
        return api_error_raw(StatusCode::BAD_REQUEST, "missing_parameter", "缺少 t 参数");
    };
    let prefix = proxy_prefix_for(&id);
    if let Some(i) = first_q(&uri, "i") {
        return build_proxied_http_response(st.webview.open_inline_page(&id, &t, &i, &prefix));
    }
    let Some(u) = first_q(&uri, "u") else {
        return api_error_raw(StatusCode::BAD_REQUEST, "missing_parameter", "缺少 u 参数");
    };
    build_proxied_http_response(
        st.webview
            .fetch_proxied(&id, &t, &u, reqwest::Method::GET, None, None, true, &prefix)
            .await,
    )
}

async fn browser_res(State(st): State<AppState>, Path(id): Path<String>, uri: Uri) -> Response {
    let (Some(t), Some(u)) = (first_q(&uri, "t"), first_q(&uri, "u")) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "missing_parameter", "缺少参数");
    };
    let prefix = proxy_prefix_for(&id);
    build_proxied_http_response(
        st.webview
            .fetch_proxied(&id, &t, &u, reqwest::Method::GET, None, None, false, &prefix)
            .await,
    )
}

async fn browser_submit_get(State(st): State<AppState>, Path(id): Path<String>, uri: Uri) -> Response {
    let mq = multi_query(&uri);
    let (Some(t), Some(u)) = (
        mq.get("t").and_then(|v| v.first()).cloned(),
        mq.get("u").and_then(|v| v.first()).cloned(),
    ) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "missing_parameter", "缺少参数");
    };
    let mut target = u;
    if let Ok(mut parsed) = url::Url::parse(&target) {
        {
            let mut pairs = parsed.query_pairs_mut();
            for (k, vals) in &mq {
                if k == "t" || k == "u" { continue; }
                for val in vals { pairs.append_pair(k, val); }
            }
        }
        target = parsed.to_string();
    }
    let prefix = proxy_prefix_for(&id);
    build_proxied_http_response(
        st.webview
            .fetch_proxied(&id, &t, &target, reqwest::Method::GET, None, None, true, &prefix)
            .await,
    )
}

async fn browser_submit_post(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    uri: Uri,
    body: axum::body::Bytes,
) -> Response {
    let (Some(t), Some(u)) = (first_q(&uri, "t"), first_q(&uri, "u")) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "missing_parameter", "缺少参数");
    };
    let ct = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/x-www-form-urlencoded");
    let prefix = proxy_prefix_for(&id);
    build_proxied_http_response(
        st.webview
            .fetch_proxied(&id, &t, &u, reqwest::Method::POST, Some(body.to_vec()), Some(ct), true, &prefix)
            .await,
    )
}


async fn browser_js_cookie(
    State(st): State<AppState>,
    Path(id): Path<String>,
    uri: Uri,
    Json(req): Json<SourceLoginCookieUpdateRequest>,
) -> Response {
    let Some(t) = first_q(&uri, "t") else {
        return api_error_raw(StatusCode::BAD_REQUEST, "missing_parameter", "缺少 t 参数");
    };
    if st.webview.resolve_ticket(&t, &id).is_none() {
        return api_error_raw(StatusCode::UNAUTHORIZED, "browser_session_expired", "内置浏览器会话已失效");
    }
    let target_url = req.url.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&id);
    let count = st.db.set_source_cookie(&id, target_url, &req.cookie).unwrap_or(0) as i32;
    if count > 0 {
        let _ = st.db.clear_source_login_expired(&id);
    }
    st.runner.page_cache.invalidate_source(&id);
    let mut resp = Json(json!({ "ok": true, "count": count })).into_response();
    resp.headers_mut().insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    resp
}

// ==================== Source Groups ====================

async fn list_source_groups(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    match st.db.list_source_groups() {
        Ok(list) => Json(list).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn rename_source_group(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SourceGroupRenameRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.rename_source_group(&req.from, &req.to) {
        Ok(n) if n > 0 => Json(SourceGroupMutationResponse { ok: true, affected: n as i32, message: "分组已重命名".into() }).into_response(),
        Ok(_) => api_error_response(StatusCode::NOT_FOUND, "group_not_found", "分组不存在", &headers),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_group", e.to_string()),
    }
}

async fn clear_source_group(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Some(name) = first_q(&uri, "name").filter(|s| !s.trim().is_empty()) else {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_group", "分组名称不能为空", &headers);
    };
    match st.db.clear_source_group(&name) {
        Ok(n) if n > 0 => Json(SourceGroupMutationResponse { ok: true, affected: n as i32, message: "分组已清除".into() }).into_response(),
        Ok(_) => api_error_response(StatusCode::NOT_FOUND, "group_not_found", "分组不存在", &headers),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_group", e.to_string()),
    }
}

// ==================== Subscriptions, Online Import & RSS ====================

async fn list_subscriptions(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    match st.db.list_subscriptions(false) {
        Ok(list) => Json(list).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn save_subscription(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SubscriptionWriteRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.save_subscription(&req) {
        Ok(sub) => Json(sub).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_subscription", e.to_string()),
    }
}

async fn delete_subscription(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.delete_subscription(id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => api_error_response(StatusCode::NOT_FOUND, "not_found", "订阅不存在", &headers),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_subscription", e.to_string()),
    }
}

async fn mark_subscription_synced(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    body: Option<Json<SubscriptionSyncedRequest>>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let imported = body.map(|Json(v)| v.imported).unwrap_or(0);
    if st.db.get_subscription(id).ok().flatten().is_none() {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "订阅不存在", &headers);
    }
    let _ = st.db.record_subscription_success(id, imported, None);
    StatusCode::NO_CONTENT.into_response()
}

async fn update_one_subscription(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Ok(Some(sub)) = st.db.get_subscription(id) else {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "订阅不存在", &headers);
    };
    match st.imports.update_subscription(&sub).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_GATEWAY, "subscription_update_failed", e),
    }
}

async fn update_all_subscriptions(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let results = st.imports.update_all_subscriptions().await;
    let updated = results.iter().filter(|(_, r)| r.is_ok()).count() as i32;
    let failed = results.len() as i32 - updated;
    Json(json!({ "updated": updated, "failed": failed })).into_response()
}

async fn online_import(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<OnlineImportRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.imports.online_import(&req.url, req.kind.as_deref(), req.dry_run).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, e.code, e.message),
    }
}

async fn list_rss_sources(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    match st.db.list_rss_sources() {
        Ok(list) => Json(list).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn import_rss_sources(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RssSourceImportRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let items = match source_codec::parse_source_list(&req.content) {
        Ok(v) => v,
        Err(e) => return api_error_raw(StatusCode::BAD_REQUEST, "import_content_invalid", e),
    };
    match st.db.import_rss_sources(&items) {
        Ok(res) => Json(res).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_request", e.to_string()),
    }
}

async fn toggle_rss_source(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RssSourceWriteRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.set_rss_source_enabled(&req.id, req.enabled) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => api_error_response(StatusCode::NOT_FOUND, "not_found", "订阅源不存在", &headers),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_request", e.to_string()),
    }
}

async fn delete_rss_source(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Some(id) = first_q(&uri, "id") else {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_id", "缺少 ID", &headers);
    };
    match st.db.delete_rss_source(&id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => api_error_response(StatusCode::NOT_FOUND, "not_found", "订阅源不存在", &headers),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

// ==================== Replace Rules & Groups ====================

#[derive(Deserialize, Default)]
struct ReplaceRuleQuery {
    q: Option<String>,
    group: Option<String>,
    scope: Option<String>,
    #[serde(rename = "bookName")]
    book_name: Option<String>,
}

async fn list_replace_rules(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ReplaceRuleQuery>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let scope = q.scope.or(q.book_name);
    match st.db.list_replace_rules(q.q.as_deref(), q.group.as_deref(), scope.as_deref()) {
        Ok(list) => Json(list).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn get_replace_rule(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    match st.db.get_replace_rule(&id) {
        Ok(Some(r)) => Json(r).into_response(),
        Ok(None) => api_error_response(StatusCode::NOT_FOUND, "not_found", "规则不存在", &headers),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn create_replace_rule(State(st): State<AppState>, headers: HeaderMap, Json(rule): Json<ReplaceRule>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.save_replace_rule(&rule) {
        Ok(saved) => Json(saved).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_rule", e.to_string()),
    }
}

async fn put_replace_rule(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(mut rule): Json<ReplaceRule>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    rule.id = id;
    match st.db.save_replace_rule(&rule) {
        Ok(saved) => Json(saved).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_rule", e.to_string()),
    }
}

async fn delete_replace_rule(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.delete_replace_rule(&id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => api_error_response(StatusCode::NOT_FOUND, "not_found", "规则不存在", &headers),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn delete_replace_rules_batch(State(st): State<AppState>, headers: HeaderMap, Json(ids): Json<Vec<String>>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let deleted = st.db.delete_replace_rules(&ids).unwrap_or(0) as i32;
    Json(json!({ "deleted": deleted })).into_response()
}

async fn toggle_replace_rules(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ReplaceRuleToggleRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let updated = st.db.toggle_replace_rules(&req.ids, req.enabled).unwrap_or(0) as i32;
    Json(json!({ "updated": updated })).into_response()
}

async fn batch_replace_rules(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<BatchReplaceRuleRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.batch_replace_rules(&req.ids, &req.action, req.group.as_deref()) {
        Ok(res) => Json(res).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_action", e.to_string()),
    }
}

async fn export_replace_rules(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let ids = multi_query(&uri).remove("id");
    match st.db.export_replace_rules(ids.as_deref()) {
        Ok(list) => Json(list).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn import_replace_rules(State(st): State<AppState>, headers: HeaderMap, body: String) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let cleaned = source_codec::strip_bom(&body);
    let effective_body = if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(cleaned) {
        if let Some(url) = obj.get("url").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
            match st.imports.fetch_text(url).await {
                Ok(t) => t,
                Err(e) => return api_error_raw(StatusCode::BAD_REQUEST, e.code, e.message),
            }
        } else {
            cleaned.to_string()
        }
    } else {
        cleaned.to_string()
    };
    let rules = match source_codec::parse_replace_rules_json(&effective_body) {
        Ok(v) => v,
        Err(e) => return api_error_raw(StatusCode::BAD_REQUEST, "invalid_rule", e),
    };
    match st.db.import_replace_rules(&rules) {
        Ok(res) => Json(res).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn preview_replace_rule(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ReplaceRulePreviewRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let rules = match req.rule {
        Some(r) => vec![r],
        None => {
            let all = st.db.get_enabled_replace_rules().unwrap_or_default();
            content_processor::filter_rules_for_scope(&all, req.book_name.as_deref(), req.source_url.as_deref(), None)
        }
    };
    let sb = st.runner.sandbox();
    let mut ctx = JsExecutionContext::default();
    let mut eval_fn = |js: &str, m: &str, bn: Option<&str>, ct: Option<&str>| -> Option<String> {
        let mut b = Map::new();
        b.insert("result".into(), Value::String(m.to_string()));
        b.insert("bookName".into(), Value::String(bn.unwrap_or("").to_string()));
        b.insert("title".into(), Value::String(ct.unwrap_or("").to_string()));
        sb.eval(js, &b, &mut ctx)
    };
    let (cleaned, applied) = content_processor::process_content(
        &req.text,
        &rules,
        req.book_name.as_deref(),
        None,
        Some(&mut eval_fn),
    );
    let changed = cleaned != req.text;
    Json(ReplaceRulePreviewResponse {
        original_text: req.text,
        cleaned_text: cleaned,
        changed,
        applied_rules: applied,
    })
    .into_response()
}

async fn list_replace_rule_groups(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    match st.db.list_replace_rule_groups() {
        Ok(list) => Json(list).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn rename_replace_rule_group(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ReplaceRuleGroupRenameRequest>,
) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if req.from.trim().is_empty() || req.to.trim().is_empty() {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_name", "分组名称不能为空");
    }
    if req.to.trim().eq_ignore_ascii_case(SOURCE_GROUP_UNGROUPED) {
        return api_error_raw(StatusCode::BAD_REQUEST, "reserved_name", "保留分组名");
    }
    match st.db.rename_replace_rule_group(&req.from, &req.to) {
        Ok(n) => Json(ReplaceRuleGroupMutationResponse { ok: true, affected: n as i32, message: "重命名成功".into() }).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_name", e.to_string()),
    }
}

async fn clear_replace_rule_group(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Some(name) = first_q(&uri, "name").filter(|s| !s.trim().is_empty()) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "missing_name", "缺少分组名称");
    };
    match st.db.clear_replace_rule_group(&name) {
        Ok(n) => Json(ReplaceRuleGroupMutationResponse { ok: true, affected: n as i32, message: "分组已清除".into() }).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "missing_name", e.to_string()),
    }
}
