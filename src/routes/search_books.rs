use crate::app::AppState;
use crate::book_kind::{BookKind, LOC_BOOK_SOURCE_ID};
use crate::i18n::{api_error_raw, api_error_response};
use crate::js_sandbox::BookContext;
use crate::models::{
    AudioDurationRequest, AudioManifestRequest, AudioPinResponse, AudioPrefetchRequest,
    AudioPrefetchResponse, BookRequest, CachedChaptersResponse, ContentRequest,
    GlobalSearchRequest, MangaManifestRequest, MangaPinResponse, MangaPrefetchRequest,
    MangaPrefetchResponse, SearchRequest, SearchResult, SearchStreamEvent,
};
use crate::routes::sources::first_q;
use crate::rule_runner::IS_BACKGROUND_FETCH;
use crate::services::media_bytes::respond_file_range;
use crate::services::media_cache::{read_cached_toc, read_cached_toc_with_age};
use axum::body::Body;
use axum::extract::ws::{CloseFrame, Message as WsMsg, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use futures::{SinkExt, StreamExt};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Semaphore};

const IMMUTABLE_PRIVATE: &str = "private, max-age=31536000, immutable";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/search/local", post(search_local))
        .route("/api/search", post(search_online))
        .route("/api/search/stream", get(search_stream_ws))
        .route("/api/books/details", post(book_details))
        .route("/api/books/chapters", post(book_chapters))
        .route("/api/books/content", post(book_content))
        .route("/api/books/images/manifest", post(manga_manifest))
        .route("/api/images/{key}", get(get_manga_image))
        .route("/api/books/images/cache/stats", get(manga_cache_stats))
        .route("/api/books/images/illustration", get(get_illustration))
        .route("/api/books/images/prefetch", post(manga_prefetch).get(manga_prefetch_status))
        .route("/api/books/images/prefetch/cancel", post(manga_prefetch_cancel))
        .route("/api/books/images/cache/pin", put(manga_cache_pin))
        .route("/api/books/images/cache", delete(manga_cache_delete))
        .route("/api/books/audio", post(audio_manifest))
        .route("/api/audio/{key}", get(get_audio_stream))
        .route("/api/audio/duration", post(report_audio_duration))
        .route("/api/books/audio/cache", post(audio_prefetch))
        .route("/api/books/audio/prefetch", get(audio_prefetch_status))
        .route("/api/books/audio/prefetch/cancel", post(audio_prefetch_cancel))
        .route("/api/books/audio/cached-chapters", get(audio_cached_chapters))
        .route("/api/audio/cache/stats", get(audio_cache_stats))
        .route("/api/audio/cache/pin", put(audio_cache_pin))
        .route("/api/audio/cache", delete(audio_cache_delete))
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

async fn search_local(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<GlobalSearchRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let res = match req.mode.as_str() {
        "shelf" => st.db.search_shelf(&req.query, req.limit),
        "toc" => st.db.search_toc(&req.query, req.limit, req.source_id.as_deref(), req.book_url.as_deref()),
        "content" => st.db.search_content(&req.query, req.limit, req.source_id.as_deref(), req.book_url.as_deref()),
        _ => return api_error_raw(StatusCode::BAD_REQUEST, "invalid_mode", "不支持的搜索模式"),
    };
    match res {
        Ok(r) => Json(r).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "search_failed", e.to_string()),
    }
}

async fn search_online(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<SearchRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let kw = req.effective_keyword().trim().to_string();
    if kw.is_empty() {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_keyword", "请输入搜索关键词", &headers);
    }
    let unscoped = req.source_ids.as_ref().map(|v| v.is_empty()).unwrap_or(true)
        && req.groups.is_empty()
        && req.group.as_deref().map(|s| s.trim().is_empty()).unwrap_or(true);
    let mut sources = st
        .db
        .list_search_source_records_for_scope(req.source_ids.as_deref(), &req.groups, req.group.as_deref())
        .unwrap_or_default();
    if unscoped && sources.len() > 20 { sources.truncate(20); }
    let sem = Arc::new(Semaphore::new(8));
    let futs = sources.into_iter().map(|src| {
        let runner = st.runner.clone();
        let kw = kw.clone();
        let sem = sem.clone();
        async move {
            let _p = sem.acquire().await.ok();
            tokio::time::timeout(Duration::from_secs(35), runner.search(&src.json, &kw))
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default()
        }
    });
    let flat: Vec<SearchResult> = futures::future::join_all(futs).await.into_iter().flatten().collect();
    Json(flat).into_response()
}

async fn search_stream_ws(State(st): State<AppState>, headers: HeaderMap, uri: Uri, ws: WebSocketUpgrade) -> Response {
    let csrf = first_q(&uri, "csrf");
    let authed = st.auth.has_websocket_session(&headers, csrf.as_deref());
    ws.on_upgrade(move |socket| handle_search_ws(socket, st, authed))
}

async fn handle_search_ws(mut socket: WebSocket, st: AppState, authed: bool) {
    if !authed {
        let _ = socket.send(WsMsg::Close(Some(CloseFrame { code: 1008, reason: "请先登录".into() }))).await;
        return;
    }
    let req: SearchRequest = loop {
        match socket.recv().await {
            Some(Ok(WsMsg::Text(t))) => match serde_json::from_str::<SearchRequest>(&t) {
                Ok(r) => break r,
                Err(_) => {
                    let ev = SearchStreamEvent {
                        event_type: "error".into(),
                        total_sources: 0, completed_sources: 0, matched_sources: 0, empty_sources: 0, failed_sources: 0, result_count: 0,
                        results: vec![],
                        message: Some("搜索参数格式无效".into()),
                    };
                    let _ = socket.send(WsMsg::Text(serde_json::to_string(&ev).unwrap().into())).await;
                    let _ = socket.send(WsMsg::Close(Some(CloseFrame { code: 1003, reason: "搜索条件无效".into() }))).await;
                    return;
                }
            },
            Some(Ok(WsMsg::Ping(p))) => { let _ = socket.send(WsMsg::Pong(p)).await; }
            _ => return,
        }
    };

    let kw = req.effective_keyword().trim().to_string();
    if kw.is_empty() {
        let ev = SearchStreamEvent {
            event_type: "error".into(),
            total_sources: 0, completed_sources: 0, matched_sources: 0, empty_sources: 0, failed_sources: 0, result_count: 0,
            results: vec![],
            message: Some("请输入搜索关键词".into()),
        };
        let _ = socket.send(WsMsg::Text(serde_json::to_string(&ev).unwrap().into())).await;
        let _ = socket.send(WsMsg::Close(Some(CloseFrame { code: 1003, reason: "搜索条件无效".into() }))).await;
        return;
    }

    let sources = st
        .db
        .list_search_source_records_for_scope(req.source_ids.as_deref(), &req.groups, req.group.as_deref())
        .unwrap_or_default();
    let total = sources.len() as i32;

    let (mut ws_tx, mut ws_rx) = socket.split();
    let start_ev = SearchStreamEvent {
        event_type: "start".into(),
        total_sources: total,
        completed_sources: 0, matched_sources: 0, empty_sources: 0, failed_sources: 0, result_count: 0,
        results: vec![],
        message: None,
    };
    if ws_tx.send(WsMsg::Text(serde_json::to_string(&start_ev).unwrap().into())).await.is_err() {
        return;
    }

    let (ev_tx, mut ev_rx) = mpsc::channel::<SearchStreamEvent>(128);
    let completed = Arc::new(AtomicI32::new(0));
    let matched = Arc::new(AtomicI32::new(0));
    let empty = Arc::new(AtomicI32::new(0));
    let failed = Arc::new(AtomicI32::new(0));
    let result_count = Arc::new(AtomicI32::new(0));
    let sem = Arc::new(Semaphore::new(10));

    let worker_handle = {
        let runner = st.runner.clone();
        let ev_tx = ev_tx.clone();
        let completed = completed.clone();
        let matched = matched.clone();
        let empty = empty.clone();
        let failed = failed.clone();
        let result_count = result_count.clone();
        tokio::spawn(async move {
            let mut handles = Vec::with_capacity(sources.len());
            for src in sources {
                let sem = sem.clone();
                let runner = runner.clone();
                let kw = kw.clone();
                let ev_tx = ev_tx.clone();
                let completed = completed.clone();
                let matched = matched.clone();
                let empty = empty.clone();
                let failed = failed.clone();
                let result_count = result_count.clone();
                handles.push(tokio::spawn(async move {
                    let Ok(_p) = sem.acquire().await else { return; };
                    let res = tokio::time::timeout(Duration::from_secs(30), runner.search(&src.json, &kw)).await;
                    match res {
                        Ok(Ok(items)) if !items.is_empty() => {
                            let n = items.len() as i32;
                            matched.fetch_add(1, Ordering::SeqCst);
                            let rc = result_count.fetch_add(n, Ordering::SeqCst) + n;
                            let _ = ev_tx.send(SearchStreamEvent {
                                event_type: "results".into(),
                                total_sources: total,
                                completed_sources: completed.load(Ordering::SeqCst),
                                matched_sources: matched.load(Ordering::SeqCst),
                                empty_sources: empty.load(Ordering::SeqCst),
                                failed_sources: failed.load(Ordering::SeqCst),
                                result_count: rc,
                                results: items,
                                message: None,
                            }).await;
                        }
                        Ok(Ok(_)) => { empty.fetch_add(1, Ordering::SeqCst); }
                        _ => { failed.fetch_add(1, Ordering::SeqCst); }
                    }
                    let comp = completed.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = ev_tx.send(SearchStreamEvent {
                        event_type: "progress".into(),
                        total_sources: total,
                        completed_sources: comp,
                        matched_sources: matched.load(Ordering::SeqCst),
                        empty_sources: empty.load(Ordering::SeqCst),
                        failed_sources: failed.load(Ordering::SeqCst),
                        result_count: result_count.load(Ordering::SeqCst),
                        results: vec![],
                        message: None,
                    }).await;
                }));
            }
            for h in handles { let _ = h.await; }
            let _ = ev_tx.send(SearchStreamEvent {
                event_type: "done".into(),
                total_sources: total,
                completed_sources: completed.load(Ordering::SeqCst),
                matched_sources: matched.load(Ordering::SeqCst),
                empty_sources: empty.load(Ordering::SeqCst),
                failed_sources: failed.load(Ordering::SeqCst),
                result_count: result_count.load(Ordering::SeqCst),
                results: vec![],
                message: None,
            }).await;
        })
    };
    drop(ev_tx);

    loop {
        tokio::select! {
            maybe_ev = ev_rx.recv() => {
                match maybe_ev {
                    Some(ev) => {
                        let is_done = ev.event_type == "done";
                        if ws_tx.send(WsMsg::Text(serde_json::to_string(&ev).unwrap().into())).await.is_err() {
                            worker_handle.abort();
                            break;
                        }
                        if is_done {
                            let _ = ws_tx.send(WsMsg::Close(None)).await;
                            break;
                        }
                    }
                    None => break,
                }
            }
            maybe_in = ws_rx.next() => {
                match maybe_in {
                    Some(Ok(WsMsg::Text(t))) if t.contains("\"cancel\"") => {
                        worker_handle.abort();
                        break;
                    }
                    Some(Ok(WsMsg::Close(_))) | None => {
                        worker_handle.abort();
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn book_details(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if BookKind::is_local_ref(Some(&req.source_id), Some(&req.book_url)) {
        if let Ok(Some(item)) = st.db.get_shelf_book(&req.source_id, &req.book_url) {
            return Json(crate::models::BookDetails {
                source_id: item.source_id,
                name: item.name,
                author: item.author,
                intro: None,
                cover_url: item.cover_url,
                toc_url: item.toc_url,
                variables: Default::default(),
                book_kind: Some("local".into()),
            })
            .into_response();
        }
    }
    let Ok(Some(src)) = st.db.get_source(&req.source_id) else {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "书源不存在", &headers);
    };
    let bctx = BookContext::from_db(&st.db, &req.source_id, &req.book_url);
    match st.runner.details(&src.json, &req.book_url, Some(bctx)).await {
        Ok(det) => Json(det).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_GATEWAY, "source_execution_failed", e.0),
    }
}

async fn book_chapters(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if BookKind::is_local_ref(Some(&req.source_id), Some(&req.book_url)) {
        if let Some(chs) = read_cached_toc(&st.db, &req.source_id, &req.book_url) {
            return Json(chs).into_response();
        }
        return Json(st.db.get_cached_chapters_fallback(&req.source_id, &req.book_url).unwrap_or_default()).into_response();
    }
    let Ok(Some(src)) = st.db.get_source(&req.source_id) else {
        if let Some(chs) = read_cached_toc(&st.db, &req.source_id, &req.book_url) {
            return Json(chs).into_response();
        }
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "书源不存在", &headers);
    };
    if req.refresh {
        let bctx = BookContext::from_db(&st.db, &req.source_id, &req.book_url);
        let fresh = tokio::time::timeout(Duration::from_secs(40), st.runner.chapters(&src.json, &req.book_url, Some(bctx))).await;
        return match fresh {
            Ok(Ok(chs)) if !chs.is_empty() => {
                if let Err(e) = st.db.save_toc_cache(&req.source_id, &req.book_url, &chs) {
                    tracing::warn!("refresh toc cache save failed: {e}");
                }
                let _ = st.db.sync_shelf_toc_total(&req.source_id, &req.book_url, chs.len() as i32);
                let mut resp = Json(chs).into_response();
                resp.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
                resp
            }
            Ok(Err(e)) => api_error_response(
                StatusCode::BAD_GATEWAY,
                "source_execution_failed",
                &format!("刷新目录失败：{}", e.0),
                &headers,
            ),
            Err(_) => api_error_response(
                StatusCode::GATEWAY_TIMEOUT,
                "source_execution_timeout",
                "刷新目录超时，请稍后重试",
                &headers,
            ),
            _ => api_error_response(
                StatusCode::BAD_GATEWAY,
                "source_execution_failed",
                "刷新目录失败：书源返回空目录，已保留原有缓存",
                &headers,
            ),
        };
    }
    if let Some((cached, age_ms)) = read_cached_toc_with_age(&st.db, &req.source_id, &req.book_url) {
        if age_ms > 5 * 60 * 1000 {
            let db_bg = st.db.clone();
            let runner_bg = st.runner.clone();
            let src_json = src.json.clone();
            let sid = req.source_id.clone();
            let burl = req.book_url.clone();
            let bctx_bg = BookContext::from_db(&db_bg, &sid, &burl);
            tokio::spawn(IS_BACKGROUND_FETCH.scope(true, async move {
                if let Ok(Ok(chs)) = tokio::time::timeout(
                    Duration::from_secs(35),
                    runner_bg.chapters(&src_json, &burl, Some(bctx_bg)),
                ).await {
                    if !chs.is_empty() {
                        let _ = db_bg.save_toc_cache(&sid, &burl, &chs);
                    }
                }
            }));
        }
        return Json(cached).into_response();
    }
    let bctx = BookContext::from_db(&st.db, &req.source_id, &req.book_url);
    let fresh = tokio::time::timeout(Duration::from_secs(40), st.runner.chapters(&src.json, &req.book_url, Some(bctx))).await;
    if let Ok(Ok(chs)) = fresh {
        if !chs.is_empty() {
            let _ = st.db.save_toc_cache(&req.source_id, &req.book_url, &chs);
            return Json(chs).into_response();
        }
    }
    let fb = st.db.get_cached_chapters_fallback(&req.source_id, &req.book_url).unwrap_or_default();
    if !fb.is_empty() { return Json(fb).into_response(); }
    api_error_response(StatusCode::BAD_GATEWAY, "source_execution_failed", "获取章节目录失败", &headers)
}

async fn book_content(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<ContentRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if req.source_id.trim().is_empty() || req.chapter_url.trim().is_empty() {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_content", "缺少书源或章节地址", &headers);
    }
    let book_url = req.book_url.as_deref().unwrap_or("");
    if !book_url.is_empty() {
        if let Ok(Some(cached)) = st.db.cached_content(&req.source_id, book_url, &req.chapter_url) {
            if crate::content_processor::is_locked_preview_content(&cached.content) {
                let _ = st.db.delete_book_content_cache_entry(&req.source_id, book_url, &req.chapter_url);
                let _ = st.db.set_source_login_expired(&req.source_id, true);
            } else {
                let _ = st.image_cache.register_chapter_illustrations(&req.source_id, book_url, &req.chapter_url, 0, &cached.content);
                return Json(cached).into_response();
            }
        }
    } else if req.source_id == LOC_BOOK_SOURCE_ID {
        if let Some(local_book_url) = req.chapter_url.rsplit_once('/').map(|(b, _)| b) {
            if let Ok(Some(cached)) = st.db.cached_content(&req.source_id, local_book_url, &req.chapter_url) {
                return Json(cached).into_response();
            }
        }
    }

    let Ok(Some(src)) = st.db.get_source(&req.source_id) else {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "书源不存在", &headers);
    };
    let book_name = if !book_url.is_empty() { st.db.cache_book_name(&req.source_id, book_url) } else { None };
    let bctx = if !book_url.is_empty() { Some(BookContext::from_db(&st.db, &req.source_id, book_url)) } else { None };
    match st.runner.content(&src.json, &req.chapter_url, book_name.as_deref(), bctx).await {
        Ok(content) => {
            if crate::content_processor::is_locked_preview_content(&content.content) {
                let _ = st.db.set_source_login_expired(&req.source_id, true);
                return api_error_raw(
                    StatusCode::BAD_GATEWAY,
                    "source_login_expired",
                    "该章节仅返回试读/登录墙内容（登录态可能已失效或未订阅），请重新登录书源后重试".to_string(),
                );
            }
            if !book_url.is_empty() {
                let _ = st.db.cache_book_content(&req.source_id, book_url, &req.chapter_url, &content);
                let _ = st.image_cache.register_chapter_illustrations(&req.source_id, book_url, &req.chapter_url, 0, &content.content);
            }
            Json(content).into_response()
        }
        Err(e) => {
            if let Some(msg) = e.0.strip_prefix(crate::content_processor::LOCKED_PREVIEW_ERR_PREFIX) {
                let _ = st.db.set_source_login_expired(&req.source_id, true);
                return api_error_raw(StatusCode::BAD_GATEWAY, "source_login_expired", msg.to_string());
            }
            api_error_raw(StatusCode::BAD_GATEWAY, "source_execution_failed", e.0)
        }
    }
}

async fn manga_manifest(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<MangaManifestRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    if req.source_id.trim().is_empty() || req.chapter_url.trim().is_empty() {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_manga", "缺少漫画章节参数");
    }
    let book_url = req.book_url.as_deref().unwrap_or(&req.chapter_url);
    match st.manga_prefetch.manifest(&req.source_id, book_url, &req.chapter_url, req.chapter_index).await {
        Ok(m) => {
            if !book_url.is_empty() && st.db.shelf_has_book(&req.source_id, book_url).unwrap_or(false) {
                let _ = st.db.set_book_kind_silently(&req.source_id, book_url, "comic");
            }
            Json(m).into_response()
        }
        Err(e) => api_error_raw(StatusCode::BAD_GATEWAY, "source_execution_failed", e),
    }
}

async fn get_manga_image(State(st): State<AppState>, headers: HeaderMap, Path(key): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    if !is_hex64(&key) {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "图片不存在", &headers);
    }
    let Ok(Some(rec)) = st.db.find_manga_image_by_url_hash(&key) else {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "图片记录不存在", &headers);
    };
    if rec.state == "ready" && !rec.cache_key.is_empty() {
        if let Some(inm) = headers.get(IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
            if inm.contains(&rec.cache_key) {
                return Response::builder()
                    .status(StatusCode::NOT_MODIFIED)
                    .header(ETAG, format!("\"{}\"", rec.cache_key))
                    .header(CACHE_CONTROL, IMMUTABLE_PRIVATE)
                    .body(Body::empty())
                    .unwrap();
            }
        }
    }
    let media_hdrs = st.db.get_source(&rec.source_id).ok().flatten()
        .map(|s| st.runner.media_headers(&s.json, &s.id)).unwrap_or_default();
    match st.image_cache.ensure_manga_image(&rec, &media_hdrs).await {
        Ok((path, ct, ck)) => match tokio::fs::read(&path).await {
            Ok(bytes) => Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, if ct.is_empty() { "image/jpeg" } else { &ct })
                .header(ETAG, format!("\"{ck}\""))
                .header(CACHE_CONTROL, IMMUTABLE_PRIVATE)
                .body(Body::from(bytes))
                .unwrap(),
            Err(_) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "cache_error", "读取图片缓存失败"),
        },
        Err(e) => api_error_raw(StatusCode::BAD_GATEWAY, "image_fetch_failed", e),
    }
}

async fn manga_cache_stats(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    Json(st.image_cache.stats()).into_response()
}

async fn get_illustration(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let (Some(source_id), Some(chapter_url), Some(url)) = (
        first_q(&uri, "sourceId"), first_q(&uri, "chapterUrl"), first_q(&uri, "url"),
    ) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_illustration", "缺少插图参数");
    };
    let book_url = first_q(&uri, "bookUrl").unwrap_or_default();
    let ch_idx = first_q(&uri, "chapterIndex").and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
    let media_hdrs = st.db.get_source(&source_id).ok().flatten()
        .map(|s| st.runner.media_headers(&s.json, &s.id)).unwrap_or_default();
    match st.image_cache.ensure_illustration(&source_id, &book_url, &chapter_url, ch_idx, &url, &media_hdrs).await {
        Ok((path, ct, ck)) => {
            if let Some(inm) = headers.get(IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
                if !ck.is_empty() && inm.contains(&ck) {
                    return Response::builder()
                        .status(StatusCode::NOT_MODIFIED)
                        .header(ETAG, format!("\"{ck}\""))
                        .header(CACHE_CONTROL, IMMUTABLE_PRIVATE)
                        .body(Body::empty())
                        .unwrap();
                }
            }
            match tokio::fs::read(&path).await {
                Ok(bytes) => Response::builder()
                    .status(StatusCode::OK)
                    .header(CONTENT_TYPE, if ct.is_empty() { "image/jpeg" } else { &ct })
                    .header(ETAG, format!("\"{ck}\""))
                    .header(CACHE_CONTROL, IMMUTABLE_PRIVATE)
                    .body(Body::from(bytes))
                    .unwrap(),
                Err(_) => api_error_raw(StatusCode::BAD_GATEWAY, "illustration_cache_failed", "读取插图失败"),
            }
        }
        Err(e) => api_error_raw(StatusCode::BAD_GATEWAY, "illustration_fetch_failed", e),
    }
}

async fn manga_prefetch(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<MangaPrefetchRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Some(book_url) = req.book_url.as_deref().filter(|s| !s.trim().is_empty()) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_manga", "缺少 bookUrl");
    };
    if !st.manga_prefetch.enabled {
        return (StatusCode::ACCEPTED, Json(MangaPrefetchResponse { queued: false, chapters: 0, reason: Some("prefetch_disabled".into()) })).into_response();
    }
    let chs = st.manga_prefetch.enqueue(&req.source_id, book_url, req.from_chapter_index, req.ahead, req.pin);
    (StatusCode::ACCEPTED, Json(MangaPrefetchResponse {
        queued: chs > 0,
        chapters: chs,
        reason: if chs > 0 { None } else { Some("nothing_to_prefetch".into()) },
    })).into_response()
}

async fn manga_prefetch_status(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    Json(st.manga_prefetch.active_statuses()).into_response()
}

async fn manga_prefetch_cancel(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<MangaPrefetchRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Some(book_url) = req.book_url.as_deref().filter(|s| !s.trim().is_empty()) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_manga", "缺少 bookUrl");
    };
    st.manga_prefetch.cancel(&req.source_id, book_url);
    StatusCode::NO_CONTENT.into_response()
}

async fn manga_cache_pin(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let (Some(sid), Some(burl)) = (first_q(&uri, "sourceId"), first_q(&uri, "bookUrl")) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_manga", "缺少参数");
    };
    let pinned = first_q(&uri, "pinned").map(|s| s != "false").unwrap_or(true);
    let _ = st.db.set_manga_book_pinned(&sid, &burl, pinned);
    Json(MangaPinResponse { source_id: sid, book_url: burl, pinned }).into_response()
}

async fn manga_cache_delete(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if first_q(&uri, "all").as_deref() == Some("true") {
        let _ = st.image_cache.comic_store.purge_all();
        let _ = st.db.delete_all_manga_image_rows();
        return StatusCode::NO_CONTENT.into_response();
    }
    let (Some(sid), Some(burl)) = (first_q(&uri, "sourceId"), first_q(&uri, "bookUrl")) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_manga", "缺少参数");
    };
    st.manga_prefetch.cancel(&sid, &burl);
    st.image_cache.delete_book_comics(&sid, &burl);
    StatusCode::NO_CONTENT.into_response()
}

async fn audio_manifest(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<AudioManifestRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    if req.source_id.trim().is_empty() || req.chapter_url.trim().is_empty() {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_audio", "缺少听书章节参数");
    }
    let book_url = req.book_url.as_deref().unwrap_or(&req.chapter_url);
    match st.audio_prefetch.manifest(&req.source_id, book_url, &req.chapter_url, req.chapter_index).await {
        Ok(m) => {
            if !book_url.is_empty() && st.db.shelf_has_book(&req.source_id, book_url).unwrap_or(false) {
                let _ = st.db.set_book_kind_silently(&req.source_id, book_url, "audio");
            }
            Json(m).into_response()
        }
        Err(e) => api_error_raw(StatusCode::BAD_GATEWAY, "source_execution_failed", e),
    }
}

async fn get_audio_stream(State(st): State<AppState>, headers: HeaderMap, Path(key): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    if !is_hex64(&key) {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "音频不存在", &headers);
    }
    let Ok(Some(rec)) = st.db.find_audio_by_key(&key) else {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "音频记录不存在", &headers);
    };
    let media_hdrs = st.db.get_source(&rec.source_id).ok().flatten()
        .map(|s| st.runner.media_headers(&s.json, &s.id)).unwrap_or_default();
    match st.audio_cache.ensure_track(&rec, &media_hdrs).await {
        Ok((path, ct)) => {
            let mime = if ct.is_empty() { "audio/mpeg" } else { &ct };
            respond_file_range(&path, mime, &headers, Some(&key), Some(IMMUTABLE_PRIVATE)).await
        }
        Err(e) => api_error_raw(StatusCode::BAD_GATEWAY, "audio_fetch_failed", e),
    }
}

async fn report_audio_duration(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<AudioDurationRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if !is_hex64(&req.key) || req.duration_ms <= 0 {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_audio", "无效的音频时长参数");
    }
    let _ = st.db.update_audio_duration(&req.key, req.duration_ms);
    if req.position_ms > 0 && (req.position_ms as f64 / req.duration_ms as f64) >= 0.80 {
        let _ = st.db.mark_audio_listened(&req.key);
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn audio_prefetch(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<AudioPrefetchRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Some(book_url) = req.book_url.as_deref().filter(|s| !s.trim().is_empty()) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_audio", "缺少 bookUrl");
    };
    if !st.audio_prefetch.enabled {
        return (StatusCode::ACCEPTED, Json(AudioPrefetchResponse { queued: false, chapters: 0, reason: Some("prefetch_disabled".into()) })).into_response();
    }
    let chs = st.audio_prefetch.enqueue(&req.source_id, book_url, req.from_chapter_index, req.ahead, req.pin);
    (StatusCode::ACCEPTED, Json(AudioPrefetchResponse {
        queued: chs > 0,
        chapters: chs,
        reason: if chs > 0 { None } else { Some("nothing_to_cache".into()) },
    })).into_response()
}

async fn audio_prefetch_status(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    Json(st.audio_prefetch.active_statuses()).into_response()
}

async fn audio_prefetch_cancel(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<AudioPrefetchRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Some(book_url) = req.book_url.as_deref().filter(|s| !s.trim().is_empty()) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_audio", "缺少 bookUrl");
    };
    st.audio_prefetch.cancel(&req.source_id, book_url);
    StatusCode::NO_CONTENT.into_response()
}

async fn audio_cached_chapters(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let (Some(sid), Some(burl)) = (first_q(&uri, "sourceId"), first_q(&uri, "bookUrl")) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_audio", "缺少参数");
    };
    let urls = st.db.ready_audio_chapters(&sid, &burl).unwrap_or_default();
    let total = read_cached_toc(&st.db, &sid, &burl).map(|c| c.len() as i32).unwrap_or(0);
    let cnt = urls.len() as i32;
    Json(CachedChaptersResponse { source_id: sid, book_url: burl, cached_chapter_urls: urls, cached_count: cnt, total_chapters: total }).into_response()
}

async fn audio_cache_stats(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    Json(st.audio_cache.stats()).into_response()
}

async fn audio_cache_pin(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let (Some(sid), Some(burl)) = (first_q(&uri, "sourceId"), first_q(&uri, "bookUrl")) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_audio", "缺少参数");
    };
    let pinned = first_q(&uri, "pinned").map(|s| s != "false").unwrap_or(true);
    let _ = st.db.set_audio_book_pinned(&sid, &burl, pinned);
    Json(AudioPinResponse { source_id: sid, book_url: burl, pinned }).into_response()
}

async fn audio_cache_delete(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if first_q(&uri, "all").as_deref() == Some("true") {
        let _ = st.audio_cache.store.purge_all();
        let _ = st.db.delete_all_audio_rows();
        return StatusCode::NO_CONTENT.into_response();
    }
    if let Some(k) = first_q(&uri, "key").filter(|k| is_hex64(k)) {
        if let Ok(Some(rec)) = st.db.find_audio_by_key(&k) {
            let _ = st.db.delete_audio_rows(&[k]);
            if !rec.file_path.is_empty() { let _ = st.audio_cache.store.delete(&rec.file_path); }
        }
        return StatusCode::NO_CONTENT.into_response();
    }
    let (Some(sid), Some(burl)) = (first_q(&uri, "sourceId"), first_q(&uri, "bookUrl")) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_audio", "缺少参数");
    };
    st.audio_prefetch.cancel(&sid, &burl);
    st.audio_cache.delete_book(&sid, &burl);
    StatusCode::NO_CONTENT.into_response()
}
