use crate::app::AppState;
use crate::book_kind::{BookKind, LOC_BOOK_SOURCE_ID};
use crate::content_processor;
use crate::db::DbError;
use crate::i18n::{api_error_raw, api_error_response};
use crate::js_sandbox::JsExecutionContext;
use crate::local_book_parser;
use crate::models::{
    BatchBookRecleanRequest, BatchBookRecleanResponse, BookCacheRangeRequest, BookCoverAttachRequest,
    BookCoverCandidateResponse, BookCoverRefreshRequest, BookCoverState, BookGroupCreateRequest,
    BookGroupPrivacyRequest, BookGroupRenameRequest, BookGroupUpdateRequest, BookGroupsOrderRequest,
    BookRecleanRequest, BookRecleanResponse, BookmarkBatchDeleteRequest, BookmarkDeleteResult,
    BookmarkListResponse, BookmarkOverviewResponse, BookmarkSaveRequest, BookmarkUpdateRequest,
    BookshelfBatchRequest, BookshelfInfoUpdateRequest, BookshelfSourceSwitchRequest,
    BookshelfStatusRequest, BookshelfWriteRequest, CachedBookRequest, CachedChaptersResponse,
    CoverRefreshRequest, CoverUploadResponse, HttpTts, HttpTtsTestRequest, LocalBookImportItem,
    LocalBookImportResponse, LocalReparseItem, LocalReparseRequest, LocalReparseResponse,
    ProgressMergeRequest, ProgressSyncSettingsUpdate, ReadingProgress, TtsSessionAck,
    TtsSessionChunkRequest, TtsSessionControlRequest, TtsSpeakRequest, WebDavBookImportRequest,
};
use crate::routes::sources::first_q;
use crate::services::cover_cache::CoverBookRef;
use crate::services::media_bytes::{looks_like_image, MAX_IMAGE_BYTES};
use crate::services::media_cache::{purge_book_media_caches, read_cached_toc};
use crate::services::tts::{default_voices, mp3_silence_preamble};
use axum::body::Body;
use axum::extract::{Multipart, Path, State};
use axum::http::header::{CACHE_CONTROL, CONNECTION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use bytes::Bytes;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::fs;
use std::sync::atomic::Ordering;
use tokio_stream::wrappers::UnboundedReceiverStream;
use uuid::Uuid;

const IMMUTABLE_PRIVATE: &str = "private, max-age=31536000, immutable";
const MAX_WEBDAV_BOOK_BYTES: u64 = 20 * 1024 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/bookshelf", get(list_bookshelf).post(save_bookshelf).delete(delete_bookshelf))
        .route("/api/bookshelf/import-local", post(import_local_books))
        .route("/api/bookshelf/import-webdav", post(import_webdav_book))
        .route("/api/bookshelf/cache", post(enqueue_book_cache).delete(cancel_book_cache))
        .route("/api/bookshelf/cached-chapters", get(get_cached_chapters))
        .route("/api/maintenance/purge-orphan-caches", post(purge_orphan_caches))
        .route("/api/bookshelf/reclean", post(reclean_book))
        .route("/api/bookshelf/batch-reclean", post(batch_reclean_books))
        .route("/api/bookshelf/refresh-covers", post(refresh_bookshelf_covers))
        .route("/api/bookshelf/self-heal-covers", post(self_heal_covers))
        .route("/api/bookshelf/reparse-local", post(reparse_local_books))
        .route("/api/bookshelf/status", put(update_bookshelf_status))
        .route("/api/bookshelf/info", put(update_bookshelf_info))
        .route("/api/bookshelf/switch-source", post(switch_bookshelf_source))
        .route("/api/bookshelf/groups", get(list_book_groups).post(create_book_group).delete(delete_book_group))
        .route("/api/bookshelf/groups/privacy", put(update_book_group_privacy))
        .route("/api/bookshelf/groups/rename", put(rename_book_group))
        .route("/api/bookshelf/groups/order", put(update_book_groups_order))
        .route("/api/bookshelf/group", put(update_single_book_group))
        .route("/api/bookshelf/batch", post(batch_bookshelf))
        .route("/api/covers/upload", post(upload_cover))
        .route("/api/covers/refresh", post(refresh_bookmark_covers))
        .route("/api/covers/book", put(attach_book_cover))
        .route("/api/covers/candidates", get(cover_candidates))
        .route("/api/covers/proxy", get(proxy_cover))
        .route("/api/covers/{key}", get(get_cover))
        .route("/api/reading-progress", get(get_reading_progress).put(put_reading_progress))
        .route("/api/progress-sync/settings", get(get_progress_sync_settings).put(put_progress_sync_settings))
        .route("/api/progress-sync/merge", post(merge_progress_sync))
        .route("/api/bookmarks", get(list_bookmarks).post(save_bookmark))
        .route("/api/bookmarks/overview", get(bookmarks_overview))
        .route("/api/bookmarks/delete-batch", post(delete_bookmarks_batch))
        .route("/api/bookmarks/{id}", put(update_bookmark).delete(delete_bookmark))
        .route("/api/tts/voices", get(list_tts_voices))
        .route("/api/tts/session", post(create_tts_session))
        .route("/api/tts/session/{id}", delete(delete_tts_session))
        .route("/api/tts/session/{id}/chunks", post(enqueue_tts_chunk))
        .route("/api/tts/session/{id}/control", post(control_tts_session))
        .route("/api/tts/session/{id}/audio", get(stream_tts_audio))
        .route("/api/tts/session/{id}/events", get(stream_tts_events))
        .route("/api/tts/speak", get(speak_tts_get).post(speak_tts_post))
        .route("/api/http-tts", get(list_http_tts).post(save_http_tts))
        .route("/api/http-tts/import", post(import_http_tts))
        .route("/api/http-tts/test", post(test_http_tts))
        .route("/api/http-tts/{id}", get(get_http_tts).delete(delete_http_tts))
}

async fn list_bookshelf(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let mut items = match st.db.list_bookshelf() {
        Ok(v) => v,
        Err(e) => return api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    };
    let manga_active: HashMap<(String, String), _> = st.manga_prefetch.active_statuses().into_iter().map(|s| ((s.source_id.clone(), s.book_url.clone()), s)).collect();
    let audio_active: HashMap<(String, String), _> = st.audio_prefetch.active_statuses().into_iter().map(|s| ((s.source_id.clone(), s.book_url.clone()), s)).collect();
    let manga_ready = st.db.ready_manga_chapter_counts_by_book().unwrap_or_default();
    let audio_ready = st.db.ready_audio_chapter_counts_by_book().unwrap_or_default();

    for item in &mut items {
        let key = (item.source_id.clone(), item.book_url.clone());
        if item.book_kind == "comic" {
            let ready = manga_ready.get(&key).copied().unwrap_or(0);
            item.cached_chapters = ready;
            if let Some(st_m) = manga_active.get(&key) {
                item.cache_state = "caching".into();
                if st_m.planned > 0 { item.total_chapters = item.total_chapters.max(st_m.planned); }
            } else if ready > 0 {
                let toc = read_cached_toc(&st.db, &item.source_id, &item.book_url).map(|c| c.len() as i32).unwrap_or(0);
                if toc > 0 { item.total_chapters = toc; if ready >= toc { item.cache_state = "ready".into(); } }
            }
        } else if item.book_kind == "audio" {
            let ready = audio_ready.get(&key).copied().unwrap_or(0);
            item.cached_chapters = ready;
            if let Some(st_a) = audio_active.get(&key) {
                item.cache_state = "caching".into();
                if st_a.planned > 0 { item.total_chapters = item.total_chapters.max(st_a.planned); }
            } else if ready > 0 {
                let toc = read_cached_toc(&st.db, &item.source_id, &item.book_url).map(|c| c.len() as i32).unwrap_or(0);
                if toc > 0 { item.total_chapters = toc; if ready >= toc { item.cache_state = "ready".into(); } }
            }
        }
    }
    Json(items).into_response()
}

async fn save_bookshelf(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookshelfWriteRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if req.source_id.trim().is_empty() || req.book_url.trim().is_empty() || req.name.trim().is_empty() {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_bookshelf", "书架数据无效", &headers);
    }
    let item = match st.db.save_bookshelf(&req, None) {
        Ok(v) => v,
        Err(e) => return api_error_raw(StatusCode::BAD_REQUEST, "invalid_bookshelf", e.to_string()),
    };
    if item.book_kind == "novel" && !BookKind::is_local_ref(Some(&item.source_id), Some(&item.book_url)) {
        let is_wv = st.db.get_source(&item.source_id).ok().flatten()
            .map(|s| st.runner.is_webview_source(&item.source_id, &s.json))
            .unwrap_or(false);
        st.book_cache.enqueue(CachedBookRequest {
            source_id: item.source_id.clone(),
            book_url: item.book_url.clone(),
            toc_url: item.toc_url.clone(),
            start_index: None,
            end_index: None,
            count: if is_wv { Some(5) } else { Some(30) },
        });
    }
    if item.cover_key.is_none() && item.cover_url.is_some() {
        let bf = st.cover_backfill.clone();
        let item_c = item.clone();
        tokio::spawn(async move { let _ = bf.backfill_book(&item_c, false).await; });
    }
    Json(item).into_response()
}

async fn delete_bookshelf(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let (Some(sid), Some(burl)) = (first_q(&uri, "sourceId"), first_q(&uri, "bookUrl")) else {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_bookshelf", "缺少书籍标识", &headers);
    };
    st.book_cache.cancel(&sid, &burl);
    purge_book_media_caches(&st.manga_prefetch, &st.audio_prefetch, &st.image_cache, &st.audio_cache, &sid, &burl);
    if let Some(book_id) = burl.strip_prefix("local://") {
        if let Ok(rd) = fs::read_dir(&st.config.local_books_dir) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with(book_id) { let _ = fs::remove_file(e.path()); }
            }
        }
    }
    if let Ok(Some(orphan_ck)) = st.db.remove_bookshelf(&sid, &burl) { st.cover_cache.delete(&orphan_ck); }
    StatusCode::NO_CONTENT.into_response()
}

fn store_local_book_and_import(st: &AppState, filename: &str, bytes: &[u8]) -> LocalBookImportItem {
    if !local_book_parser::is_supported(filename) {
        return LocalBookImportItem { filename: filename.into(), success: false, book_url: None, name: None, author: None, total_chapters: 0, error: Some("仅支持 TXT / EPUB 格式".into()) };
    }
    let parsed = match local_book_parser::parse_local_book(filename, bytes) {
        Ok(p) => p,
        Err(e) => return LocalBookImportItem { filename: filename.into(), success: false, book_url: None, name: None, author: None, total_chapters: 0, error: Some(e) },
    };
    let book_id = Uuid::new_v4().simple().to_string();
    let ext = filename.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_else(|| "txt".into());
    let dest = st.config.local_books_dir.join(format!("{book_id}.{ext}"));
    let _ = fs::create_dir_all(&st.config.local_books_dir);
    let _ = fs::write(&dest, bytes);

    let book_url = format!("local://{book_id}");
    let book_ref = CoverBookRef { source_id: LOC_BOOK_SOURCE_ID.into(), book_url: book_url.clone(), name: Some(parsed.title.clone()) };
    let saved_cover = parsed.cover_bytes.as_deref().and_then(|cb| {
        st.cover_cache.save_bytes(cb, parsed.cover_content_type.as_deref(), Some(&book_ref), None).ok()
    });
    let cover_tuple = saved_cover.as_ref().map(|c| (c.key.as_str(), c.content_type.as_str(), Some(c.file_path.as_str())));
    match st.db.import_local_book(&book_id, &parsed, cover_tuple) {
        Ok(item) => LocalBookImportItem { filename: filename.into(), success: true, book_url: Some(item.book_url), name: Some(item.name), author: item.author, total_chapters: parsed.chapters.len() as i32, error: None },
        Err(e) => LocalBookImportItem { filename: filename.into(), success: false, book_url: None, name: None, author: None, total_chapters: 0, error: Some(e.to_string()) },
    }
}

async fn import_local_books(State(st): State<AppState>, headers: HeaderMap, mut multipart: Multipart) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let mut results = Vec::new();
    while let Ok(Some(field)) = multipart.next_field().await {
        let Some(fname) = field.file_name().map(String::from) else { continue; };
        let Ok(bytes) = field.bytes().await else { continue; };
        results.push(store_local_book_and_import(&st, &fname, &bytes));
    }
    let total = results.len() as i32;
    let imported = results.iter().filter(|r| r.success).count() as i32;
    Json(LocalBookImportResponse { total, imported, failed: total - imported, results }).into_response()
}

async fn import_webdav_book(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<WebDavBookImportRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if req.path.trim().is_empty() { return api_error_response(StatusCode::BAD_REQUEST, "invalid_book", "缺少文件路径", &headers); }
    let target = match st.webdav.resolve(&req.path) { Ok(p) => p, Err(e) => return api_error_raw(StatusCode::FORBIDDEN, "invalid_path", e) };
    if !target.is_file() { return api_error_response(StatusCode::NOT_FOUND, "not_found", "文件不存在", &headers); }
    let fname = target.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    if !local_book_parser::is_supported(&fname) { return api_error_response(StatusCode::BAD_REQUEST, "unsupported_format", "不支持的格式", &headers); }
    if fs::metadata(&target).map(|m| m.len()).unwrap_or(0) > MAX_WEBDAV_BOOK_BYTES { return api_error_response(StatusCode::BAD_REQUEST, "too_large", "文件超过 20 MiB 限制", &headers); }
    let Ok(bytes) = fs::read(&target) else { return api_error_response(StatusCode::INTERNAL_SERVER_ERROR, "read_failed", "读取文件失败", &headers); };
    let item = store_local_book_and_import(&st, &fname, &bytes);
    let ok = item.success;
    Json(LocalBookImportResponse { total: 1, imported: if ok { 1 } else { 0 }, failed: if ok { 0 } else { 1 }, results: vec![item] }).into_response()
}

async fn enqueue_book_cache(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookCacheRangeRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Ok(Some(book)) = st.db.get_shelf_book(&req.source_id, &req.book_url) else {
        return api_error_response(StatusCode::NOT_FOUND, "not_found", "书籍不在书架上", &headers);
    };
    if BookKind::is_local_ref(Some(&book.source_id), Some(&book.book_url)) {
        return (StatusCode::ACCEPTED, Json(json!({ "status": "ready" }))).into_response();
    }
    let from = req.start_index.unwrap_or(0).max(0);
    let ahead = req.end_index.map(|e| (e - from).max(0)).or_else(|| req.count.map(|c| (c - 1).max(0))).unwrap_or(2000);
    match book.book_kind.as_str() {
        "comic" => {
            if !st.manga_prefetch.enabled { return (StatusCode::ACCEPTED, Json(json!({ "status": "prefetch_disabled" }))).into_response(); }
            let n = st.manga_prefetch.enqueue(&book.source_id, &book.book_url, from, ahead, false);
            (StatusCode::ACCEPTED, Json(json!({ "status": if n > 0 { "queued" } else { "nothing_to_prefetch" } }))).into_response()
        }
        "audio" => {
            if !st.audio_prefetch.enabled { return (StatusCode::ACCEPTED, Json(json!({ "status": "prefetch_disabled" }))).into_response(); }
            let n = st.audio_prefetch.enqueue(&book.source_id, &book.book_url, from, ahead, false);
            (StatusCode::ACCEPTED, Json(json!({ "status": if n > 0 { "queued" } else { "nothing_to_prefetch" } }))).into_response()
        }
        _ => {
            // 手动缓存入口未指定范围（全本缓存 / 书架卡片“缓存全本”）必须覆盖整本，
            // 不能落进 run_book_cache 的自动预取默认 30/5 章上限。
            let end_index = req.end_index;
            let count = match (req.count, end_index) {
                (Some(c), _) => Some(c),
                (None, None) => Some(ahead),
                (None, Some(_)) => None,
            };
            st.book_cache.enqueue(CachedBookRequest {
                source_id: book.source_id,
                book_url: book.book_url,
                toc_url: book.toc_url,
                start_index: req.start_index,
                end_index,
                count,
            });
            (StatusCode::ACCEPTED, Json(json!({ "status": "queued" }))).into_response()
        }
    }
}

async fn get_cached_chapters(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let (Some(sid), Some(burl)) = (first_q(&uri, "sourceId"), first_q(&uri, "bookUrl")) else {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_bookshelf", "缺少参数", &headers);
    };
    let kind = st.db.get_book_kind(&sid, &burl);
    let urls: Vec<String> = match kind.as_str() {
        "comic" => st.db.list_ready_manga_chapter_urls(&sid, &burl).unwrap_or_default(),
        "audio" => st.db.ready_audio_chapters(&sid, &burl).unwrap_or_default(),
        _ => st.db.cached_chapter_urls(&sid, &burl).unwrap_or_default().into_iter().collect(),
    };
    let total = read_cached_toc(&st.db, &sid, &burl).map(|c| c.len() as i32).unwrap_or(0);
    let cnt = urls.len() as i32;
    Json(CachedChaptersResponse { source_id: sid, book_url: burl, cached_chapter_urls: urls, cached_count: cnt, total_chapters: total }).into_response()
}

async fn cancel_book_cache(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let (Some(sid), Some(burl)) = (first_q(&uri, "sourceId"), first_q(&uri, "bookUrl")) else {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_bookshelf", "缺少参数", &headers);
    };
    let clear = first_q(&uri, "clearData").as_deref() == Some("true");
    st.book_cache.cancel(&sid, &burl);
    st.manga_prefetch.cancel(&sid, &burl);
    st.audio_prefetch.cancel(&sid, &burl);
    if clear {
        let _ = st.db.clear_book_cache_content(&sid, &burl);
        st.image_cache.delete_book_illustrations(&sid, &burl);
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn purge_orphan_caches(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.purge_orphan_text_caches() {
        Ok(res) => Json(res).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

fn reclean_one(st: &AppState, source_id: &str, book_url: &str) -> BookRecleanResponse {
    let book_name = st.db.cache_book_name(source_id, book_url);
    let source_name = st.db.get_source_name(source_id).ok().flatten();
    let all_rules = st.db.get_enabled_replace_rules().unwrap_or_default();
    let scoped = content_processor::filter_rules_for_scope(&all_rules, book_name.as_deref(), Some(source_id), source_name.as_deref());
    let rows = st.db.list_cached_contents_for_reclean(source_id, book_url).unwrap_or_default();
    let total = rows.len() as i32;
    let sb = st.runner.sandbox();
    let mut ctx = JsExecutionContext::default();
    let mut updates = Vec::new();
    for (ch_url, raw_t, raw_c) in rows {
        let mut eval_fn = |js: &str, m: &str, bn: Option<&str>, ct: Option<&str>| -> Option<String> {
            let mut b = Map::new();
            b.insert("result".into(), Value::String(m.to_string()));
            b.insert("bookName".into(), Value::String(bn.unwrap_or("").to_string()));
            b.insert("title".into(), Value::String(ct.unwrap_or("").to_string()));
            sb.eval(js, &b, &mut ctx)
        };
        let (clean_c, _) = content_processor::process_content(&raw_c, &scoped, book_name.as_deref(), raw_t.as_deref(), Some(&mut eval_fn));
        let clean_t = raw_t.as_deref().map(|t| {
            let mut eval_fn2 = |js: &str, m: &str, bn: Option<&str>, ct: Option<&str>| -> Option<String> {
                let mut b = Map::new();
                b.insert("result".into(), Value::String(m.to_string()));
                b.insert("bookName".into(), Value::String(bn.unwrap_or("").to_string()));
                b.insert("title".into(), Value::String(ct.unwrap_or("").to_string()));
                sb.eval(js, &b, &mut ctx)
            };
            content_processor::process_title(t, &scoped, book_name.as_deref(), Some(&mut eval_fn2)).0
        });
        updates.push((ch_url, clean_t, clean_c, raw_t, raw_c));
    }
    let recleaned = st.db.update_recleaned_contents(source_id, book_url, &updates).unwrap_or(0) as i32;
    BookRecleanResponse { source_id: source_id.into(), book_url: book_url.into(), recleaned_chapters: recleaned, total_chapters: total }
}

async fn reclean_book(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookRecleanRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if req.source_id.trim().is_empty() || req.book_url.trim().is_empty() {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_request", "参数缺失", &headers);
    }
    let st_c = st.clone();
    let res = tokio::task::spawn_blocking(move || reclean_one(&st_c, &req.source_id, &req.book_url)).await.unwrap();
    Json(res).into_response()
}

async fn batch_reclean_books(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BatchBookRecleanRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let st_c = st.clone();
    let res = tokio::task::spawn_blocking(move || {
        let mut results = Vec::new();
        let mut total_recleaned = 0i32;
        for b in req.books {
            let r = reclean_one(&st_c, &b.source_id, &b.book_url);
            total_recleaned += r.recleaned_chapters;
            results.push(r);
        }
        BatchBookRecleanResponse { total_recleaned, results }
    }).await.unwrap();
    Json(res).into_response()
}

async fn refresh_bookshelf_covers(State(st): State<AppState>, headers: HeaderMap, body: Option<Json<CoverRefreshRequest>>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let req = body.map(|Json(v)| v).unwrap_or_default();
    Json(st.cover_backfill.refresh_bookshelf_covers(req.source_id.as_deref(), req.book_url.as_deref(), req.deep, None).await).into_response()
}

async fn self_heal_covers(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if !st.config.cover_self_heal_enabled {
        return api_error_raw(StatusCode::SERVICE_UNAVAILABLE, "selfheal_disabled", "封面自愈已关闭");
    }
    let limit = first_q(&uri, "limit").and_then(|s| s.parse::<usize>().ok()).unwrap_or(20).clamp(1, 500);
    let r = st.cover_backfill.run_self_heal_round(limit).await;
    Json(json!({ "ran": true, "round": 1, "missing": r.total, "attempted": r.total, "healed": r.refreshed, "failed": r.failed, "backoffSkipped": 0, "remaining": r.failed })).into_response()
}

async fn reparse_local_books(State(st): State<AppState>, headers: HeaderMap, body: Option<Json<LocalReparseRequest>>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let targets: Vec<_> = st.db.list_bookshelf().unwrap_or_default().into_iter()
        .filter(|b| BookKind::is_local_ref(Some(&b.source_id), Some(&b.book_url)))
        .filter(|b| req.book_url.as_deref().map(|u| u == b.book_url).unwrap_or(true))
        .collect();
    let mut items = Vec::new();
    let (mut reparsed, mut skipped, mut failed, mut chapters_sum) = (0, 0, 0, 0);
    for b in targets {
        let Some(book_id) = b.book_url.strip_prefix("local://") else {
            skipped += 1;
            items.push(LocalReparseItem { book_url: b.book_url, name: b.name, chapters: 0, status: "skipped".into(), error: None });
            continue;
        };
        let found_file = fs::read_dir(&st.config.local_books_dir).ok().and_then(|rd| {
            rd.flatten().map(|e| e.path()).find(|p| p.file_name().and_then(|s| s.to_str()).map(|n| n.starts_with(book_id)).unwrap_or(false))
        });
        let Some(path) = found_file else {
            skipped += 1;
            items.push(LocalReparseItem { book_url: b.book_url, name: b.name, chapters: 0, status: "skipped".into(), error: Some("原始本地文件缺失".into()) });
            continue;
        };
        let fname = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        match fs::read(&path).map_err(|e| e.to_string()).and_then(|bytes| local_book_parser::parse_local_book(&fname, &bytes)) {
            Ok(parsed) => {
                let n = st.db.replace_local_book_cache(book_id, &parsed).unwrap_or(0);
                reparsed += 1; chapters_sum += n;
                items.push(LocalReparseItem { book_url: b.book_url, name: b.name, chapters: n, status: "reparsed".into(), error: None });
            }
            Err(e) => {
                failed += 1;
                items.push(LocalReparseItem { book_url: b.book_url, name: b.name, chapters: 0, status: "failed".into(), error: Some(e) });
            }
        }
    }
    Json(LocalReparseResponse { total: items.len() as i32, reparsed, skipped, failed, chapters: chapters_sum, items }).into_response()
}

async fn update_bookshelf_status(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookshelfStatusRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.set_bookshelf_completed(&req.source_id, &req.book_url, req.completed) {
        Ok(true) => match st.db.get_shelf_book(&req.source_id, &req.book_url) {
            Ok(Some(item)) => Json(item).into_response(),
            _ => api_error_response(StatusCode::NOT_FOUND, "not_found", "书籍不存在", &headers),
        },
        Ok(false) => api_error_response(StatusCode::NOT_FOUND, "not_found", "书籍不存在", &headers),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_bookshelf", e.to_string()),
    }
}

async fn update_bookshelf_info(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookshelfInfoUpdateRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let prev_var = st.db.get_book_variable(&req.source_id, &req.book_url).ok().flatten();
    if let Some(ck) = req.cover_key.as_deref().filter(|s| !s.trim().is_empty()) {
        st.cover_cache.adopt(ck, &CoverBookRef { source_id: req.source_id.clone(), book_url: req.book_url.clone(), name: Some(req.name.clone()) });
    }
    match st.db.update_bookshelf_info(&req, None) {
        Ok((item, orphan)) => {
            if let Some(ck) = orphan { st.cover_cache.delete(&ck); }
            if req.custom_variable.is_some() && item.variable != prev_var {
                st.audio_prefetch.cancel(&req.source_id, &req.book_url);
                st.audio_cache.delete_book(&req.source_id, &req.book_url);
            }
            Json(item).into_response()
        }
        Err(DbError::NotFound(_)) => api_error_response(StatusCode::NOT_FOUND, "not_found", "书籍不存在", &headers),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_bookshelf", e.to_string()),
    }
}

async fn switch_bookshelf_source(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookshelfSourceSwitchRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    st.book_cache.cancel(&req.old_source_id, &req.old_book_url);
    purge_book_media_caches(&st.manga_prefetch, &st.audio_prefetch, &st.image_cache, &st.audio_cache, &req.old_source_id, &req.old_book_url);
    match st.db.switch_bookshelf(&req.old_source_id, &req.old_book_url, &req.book, None, req.alternate_sources.as_deref()) {
        Ok((item, orphan)) => {
            if let Some(ck) = orphan { st.cover_cache.delete(&ck); }
            Json(item).into_response()
        }
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_bookshelf", e.to_string()),
    }
}

async fn list_book_groups(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    match st.db.list_book_groups() { Ok(v) => Json(v).into_response(), Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()) }
}

async fn create_book_group(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookGroupCreateRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.create_book_group(&req.name, req.is_private) {
        Ok(g) => (StatusCode::CREATED, Json(g)).into_response(),
        Err(DbError::AlreadyExists(_)) => api_error_response(StatusCode::CONFLICT, "group_exists", "分组已存在", &headers),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_group", e.to_string()),
    }
}

async fn update_book_group_privacy(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookGroupPrivacyRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.update_book_group_privacy(&req.name, req.is_private) {
        Ok(g) => Json(g).into_response(),
        Err(DbError::NotFound(_)) => api_error_response(StatusCode::NOT_FOUND, "not_found", "分组不存在", &headers),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "group_error", e.to_string()),
    }
}

async fn rename_book_group(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookGroupRenameRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.rename_book_group(&req.old_name, &req.new_name) {
        Ok(g) => Json(g).into_response(),
        Err(DbError::NotFound(_)) => api_error_response(StatusCode::NOT_FOUND, "not_found", "分组不存在", &headers),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "group_error", e.to_string()),
    }
}

async fn update_book_groups_order(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookGroupsOrderRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let _ = st.db.update_book_groups_order(&req.group_names);
    Json(st.db.list_book_groups().unwrap_or_default()).into_response()
}

async fn delete_book_group(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let Some(name) = first_q(&uri, "name").filter(|s| !s.trim().is_empty()) else {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_group", "分组名称不能为空", &headers);
    };
    match st.db.delete_book_group(&name) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => api_error_response(StatusCode::NOT_FOUND, "not_found", "分组不存在", &headers),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_group", e.to_string()),
    }
}

async fn update_single_book_group(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookGroupUpdateRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.update_book_group(&req.source_id, &req.book_url, req.group_name.as_deref()) {
        Ok(true) => match st.db.get_shelf_book(&req.source_id, &req.book_url) {
            Ok(Some(item)) => Json(item).into_response(),
            _ => api_error_response(StatusCode::NOT_FOUND, "not_found", "书籍不存在", &headers),
        },
        Ok(false) => api_error_response(StatusCode::NOT_FOUND, "not_found", "书籍不存在", &headers),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_bookshelf", e.to_string()),
    }
}

async fn batch_bookshelf(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookshelfBatchRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if req.action == "delete" {
        for it in &req.items {
            st.book_cache.cancel(&it.source_id, &it.book_url);
            purge_book_media_caches(&st.manga_prefetch, &st.audio_prefetch, &st.image_cache, &st.audio_cache, &it.source_id, &it.book_url);
        }
    }
    match st.db.batch_bookshelf_operation(&req) {
        Ok((affected, orphans)) => {
            for ck in orphans { st.cover_cache.delete(&ck); }
            Json(json!({ "affected": affected })).into_response()
        }
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_bookshelf", e.to_string()),
    }
}

async fn upload_cover(State(st): State<AppState>, headers: HeaderMap, mut multipart: Multipart) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    while let Ok(Some(field)) = multipart.next_field().await {
        if field.file_name().is_none() { continue; }
        let ct = field.content_type().map(String::from);
        let Ok(bytes) = field.bytes().await else { return api_error_raw(StatusCode::BAD_REQUEST, "invalid_cover", "读取封面数据失败"); };
        if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES || !looks_like_image(&bytes) {
            return api_error_raw(StatusCode::BAD_REQUEST, "invalid_cover", "封面图片格式无效或超过 5 MiB");
        }
        match st.cover_cache.save_bytes(&bytes, ct.as_deref(), None, None) {
            Ok(saved) => return Json(CoverUploadResponse { url: format!("/api/covers/{}", saved.key), cover_key: saved.key, content_type: saved.content_type }).into_response(),
            Err(e) => return api_error_raw(StatusCode::BAD_REQUEST, "invalid_cover", e),
        }
    }
    api_error_raw(StatusCode::BAD_REQUEST, "invalid_cover", "未上传封面文件")
}


async fn proxy_cover(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let Some(raw_url) = first_q(&uri, "url").filter(|s| !s.trim().is_empty()) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_cover", "缺少封面地址");
    };
    let normalized = if raw_url.trim().starts_with("//") {
        format!("https:{}", raw_url.trim())
    } else {
        raw_url.trim().to_string()
    };
    let hdrs = first_q(&uri, "sourceId")
        .and_then(|sid| st.db.get_source(&sid).ok().flatten())
        .map(|s| st.runner.media_headers(&s.json, &s.id))
        .unwrap_or_default();
    match st.cover_cache.fetch_or_get_proxy(&normalized, &hdrs).await {
        Some((bytes, ct)) => Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, ct)
            .header(CACHE_CONTROL, "private, max-age=86400")
            .body(Body::from(bytes))
            .unwrap(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn get_cover(State(st): State<AppState>, headers: HeaderMap, Path(key): Path<String>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let Some(path) = st.cover_cache.file(&key) else { return StatusCode::NOT_FOUND.into_response(); };
    let ct = st.db.cover_content_type(&key).ok().flatten().filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| mime_guess::from_path(&path).first_or_octet_stream().to_string());
    match tokio::fs::read(&path).await {
        Ok(bytes) => Response::builder().status(StatusCode::OK).header(CONTENT_TYPE, ct).header(CACHE_CONTROL, IMMUTABLE_PRIVATE).body(Body::from(bytes)).unwrap(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn refresh_bookmark_covers(State(st): State<AppState>, headers: HeaderMap, Json(mut req): Json<BookCoverRefreshRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if req.books.len() > 120 { req.books.truncate(120); }
    Json(st.cover_backfill.refresh_bookmark_covers(&req).await).into_response()
}

async fn attach_book_cover(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookCoverAttachRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if req.book_name.trim().is_empty() { return api_error_raw(StatusCode::BAD_REQUEST, "invalid_cover", "书名不能为空"); }
    if req.remove {
        let old_reg = st.db.clear_book_cover(&req.book_name, req.book_author.as_deref()).ok().flatten();
        let old_shelf = st.db.clear_cover_on_shelf_rows(&req.book_name, req.book_author.as_deref()).unwrap_or_default();
        for ck in old_reg.into_iter().chain(old_shelf) {
            if !st.db.is_cover_key_referenced(&ck).unwrap_or(true) {
                let _ = st.db.delete_cover_cache_row(&ck);
                st.cover_cache.delete(&ck);
            }
        }
        return Json(BookCoverState { book_name: req.book_name, book_author: req.book_author, cover_key: None, cover_missing: false, cover_attempts: 0 }).into_response();
    }
    let final_key = if let Some(ck) = req.cover_key.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(ck.to_string())
    } else if let Some(cu) = req.cover_url.as_deref().filter(|s| !s.trim().is_empty()) {
        let hdrs = req.source_id.as_deref().and_then(|sid| st.db.get_source(sid).ok().flatten())
            .map(|s| st.runner.media_headers(&s.json, &s.id)).unwrap_or_default();
        st.cover_cache.cache_url(cu, None, &hdrs).await.map(|c| c.key)
    } else { None };
    let Some(ck) = final_key else { return api_error_raw(StatusCode::BAD_REQUEST, "invalid_cover", "无法获取有效封面"); };
    let _ = st.db.save_book_cover(&req.book_name, req.book_author.as_deref(), &ck);
    let _ = st.db.attach_cover_to_shelf_rows(&req.book_name, req.book_author.as_deref(), &ck);
    Json(BookCoverState { book_name: req.book_name, book_author: req.book_author, cover_key: Some(ck), cover_missing: false, cover_attempts: 0 }).into_response()
}

async fn cover_candidates(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let Some(book_name) = first_q(&uri, "bookName").filter(|s| !s.trim().is_empty()) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_cover", "缺少 bookName");
    };
    let author = first_q(&uri, "bookAuthor");
    let by_author = first_q(&uri, "byAuthor").as_deref() == Some("true");
    Json(BookCoverCandidateResponse { items: st.cover_backfill.search_cover_candidates(&book_name, author.as_deref(), by_author).await }).into_response()
}

async fn get_reading_progress(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let (Some(sid), Some(burl)) = (first_q(&uri, "sourceId"), first_q(&uri, "bookUrl")) else {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_progress", "缺少参数", &headers);
    };
    match st.db.get_progress(&sid, &burl) {
        Ok(Some(p)) => Json(p).into_response(),
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn put_reading_progress(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<ReadingProgress>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if req.source_id.trim().is_empty() || req.book_url.trim().is_empty() || req.chapter_index < 0 {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_progress", "阅读进度无效", &headers);
    }
    match st.db.save_progress(&req) {
        Ok(saved) => {
            let sync = st.progress_sync.clone();
            let p_clone = saved.clone();
            tokio::task::spawn_blocking(move || sync.sync_progress_to_file(&p_clone));
            Json(saved).into_response()
        }
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_progress", e.to_string()),
    }
}

async fn get_progress_sync_settings(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    Json(st.progress_sync.settings()).into_response()
}

async fn put_progress_sync_settings(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<ProgressSyncSettingsUpdate>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.progress_sync.update_directory(&req.directory_name) {
        Ok(s) => Json(s).into_response(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_path", e),
    }
}

async fn merge_progress_sync(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<ProgressMergeRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    let mut res = st.progress_sync.merge(&req);
    if res.source == "db" { res.source = "database".into(); }
    Json(res).into_response()
}

async fn list_bookmarks(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let Some(bn) = first_q(&uri, "bookName").filter(|s| !s.trim().is_empty()) else {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_bookmark_query", "缺少 bookName");
    };
    let ba = first_q(&uri, "bookAuthor");
    match st.db.list_bookmarks(&bn, ba.as_deref()) {
        Ok(items) => Json(BookmarkListResponse { items }).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn bookmarks_overview(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    match st.db.list_bookmark_books() {
        Ok(items) => Json(BookmarkOverviewResponse { items }).into_response(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn save_bookmark(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookmarkSaveRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if req.book_name.trim().is_empty() || req.chapter_index < 0 || req.chapter_pos < 0 {
        return api_error_raw(StatusCode::BAD_REQUEST, "invalid_bookmark", "书签参数无效");
    }
    match st.db.save_bookmark(&req) { Ok(bm) => Json(bm).into_response(), Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_bookmark", e.to_string()) }
}

async fn update_bookmark(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i64>, Json(req): Json<BookmarkUpdateRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.update_bookmark(id, &req) {
        Ok(Some(bm)) => Json(bm).into_response(),
        Ok(None) => api_error_raw(StatusCode::NOT_FOUND, "bookmark_not_found", "书签不存在"),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_bookmark", e.to_string()),
    }
}

async fn delete_bookmark(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.delete_bookmark(id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => api_error_raw(StatusCode::NOT_FOUND, "bookmark_not_found", "书签不存在"),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "invalid_bookmark", e.to_string()),
    }
}

async fn delete_bookmarks_batch(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<BookmarkBatchDeleteRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if req.ids.is_empty() && req.books.is_empty() { return api_error_raw(StatusCode::BAD_REQUEST, "invalid_bookmark", "缺少删除目标"); }
    let d1 = st.db.delete_bookmarks(&req.ids).unwrap_or(0);
    let d2 = st.db.delete_bookmarks_by_books(&req.books).unwrap_or(0);
    Json(BookmarkDeleteResult { deleted: d1 + d2 }).into_response()
}

async fn list_tts_voices(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    Json(default_voices()).into_response()
}

async fn create_tts_session(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let sess = match st.auth.require_session(&headers, true) { Ok(s) => s, Err(r) => return r };
    Json(st.tts.create_session(&sess.id)).into_response()
}

async fn enqueue_tts_chunk(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<TtsSessionChunkRequest>) -> Response {
    let sess = match st.auth.require_session(&headers, true) { Ok(s) => s, Err(r) => return r };
    match st.tts.enqueue_chunk(&id, &sess.id, req) {
        Ok(accepted) => Json(TtsSessionAck { accepted }).into_response(),
        Err(("tts_session_not_found", m)) => api_error_raw(StatusCode::NOT_FOUND, "tts_session_not_found", m),
        Err(("tts_session_busy", m)) => api_error_raw(StatusCode::CONFLICT, "tts_session_busy", m),
        Err((code, m)) => api_error_raw(StatusCode::BAD_REQUEST, code, m),
    }
}

async fn control_tts_session(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<TtsSessionControlRequest>) -> Response {
    let sess = match st.auth.require_session(&headers, true) { Ok(s) => s, Err(r) => return r };
    match st.tts.control(&id, &sess.id, &req.action) {
        Ok(accepted) => Json(TtsSessionAck { accepted }).into_response(),
        Err("tts_session_not_found") => api_error_response(StatusCode::NOT_FOUND, "tts_session_not_found", "朗读会话不存在", &headers),
        Err(code) => api_error_response(StatusCode::BAD_REQUEST, code, "不支持的朗读操作", &headers),
    }
}

async fn delete_tts_session(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let sess = match st.auth.require_session(&headers, true) { Ok(s) => s, Err(r) => return r };
    if st.tts.get_owned(&id, &sess.id).is_none() {
        return api_error_response(StatusCode::NOT_FOUND, "tts_session_not_found", "朗读会话不存在", &headers);
    }
    st.tts.close_session(&id, "removed");
    StatusCode::NO_CONTENT.into_response()
}

async fn stream_tts_audio(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let user = match st.auth.require_session(&headers, false) { Ok(s) => s, Err(r) => return r };
    let Some(sess) = st.tts.get_owned(&id, &user.id) else {
        return api_error_response(StatusCode::NOT_FOUND, "tts_session_not_found", "朗读会话不存在", &headers);
    };
    sess.audio_attached.store(true, Ordering::SeqCst);
    let mut rx = sess.audio_tx.subscribe();
    let (tx, out_rx) = tokio::sync::mpsc::unbounded_channel::<Result<Bytes, Infallible>>();
    let _ = tx.send(Ok(Bytes::from(mp3_silence_preamble())));
    let sess_c = sess.clone();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(chunk) => { if tx.send(Ok(chunk)).is_err() { break; } }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
            if sess_c.closed.load(Ordering::SeqCst) { break; }
        }
        sess_c.audio_attached.store(false, Ordering::SeqCst);
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "audio/mpeg")
        .header(CACHE_CONTROL, "no-store, no-cache, no-transform")
        .header("X-Accel-Buffering", "no")
        .header(CONNECTION, "keep-alive")
        .body(Body::from_stream(UnboundedReceiverStream::new(out_rx)))
        .unwrap()
}

async fn stream_tts_events(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let user = match st.auth.require_session(&headers, false) { Ok(s) => s, Err(r) => return r };
    let Some(sess) = st.tts.get_owned(&id, &user.id) else {
        return api_error_response(StatusCode::NOT_FOUND, "tts_session_not_found", "朗读会话不存在", &headers);
    };
    let mut rx = sess.event_tx.subscribe();
    let (tx, out_rx) = tokio::sync::mpsc::unbounded_channel::<Result<Event, Infallible>>();
    tokio::spawn(async move {
        while let Ok(ev) = rx.recv().await {
            let ev_name = if ev.event_type == "error" { "tts_error" } else { ev.event_type.as_str() };
            let terminal = ev.event_type == "stopped" || ev.event_type == "error";
            let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into());
            if tx.send(Ok(Event::default().event(ev_name).data(data))).is_err() { break; }
            if terminal { break; }
        }
    });
    let mut resp = Sse::new(UnboundedReceiverStream::new(out_rx)).keep_alive(KeepAlive::default()).into_response();
    resp.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store, no-cache, no-transform"));
    resp.headers_mut().insert("X-Accel-Buffering", HeaderValue::from_static("no"));
    resp
}

async fn speak_tts_post(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<TtsSpeakRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    if req.text.trim().is_empty() { return api_error_response(StatusCode::BAD_REQUEST, "invalid_text", "朗读文本不能为空", &headers); }
    match st.tts.speak_once(&req).await {
        Ok((bytes, ct)) => Response::builder().status(StatusCode::OK).header(CONTENT_TYPE, ct).body(Body::from(bytes)).unwrap(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "tts_failed", e),
    }
}

async fn speak_tts_get(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    let Some(text) = first_q(&uri, "text").filter(|s| !s.trim().is_empty()) else {
        return api_error_response(StatusCode::BAD_REQUEST, "invalid_text", "朗读文本不能为空", &headers);
    };
    let voice = first_q(&uri, "voice").unwrap_or_else(|| "zh-CN-XiaoxiaoNeural".into());
    let rate = first_q(&uri, "rate").and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
    let pitch = first_q(&uri, "pitch").and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
    match st.tts.edge.synthesize(&text, &voice, rate, pitch).await {
        Ok(bytes) => Response::builder().status(StatusCode::OK).header(CONTENT_TYPE, "audio/mpeg").body(Body::from(bytes)).unwrap(),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "tts_failed", e),
    }
}

async fn list_http_tts(State(st): State<AppState>, headers: HeaderMap, uri: Uri) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    match st.db.list_http_tts(first_q(&uri, "query").as_deref()) { Ok(v) => Json(v).into_response(), Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()) }
}

async fn get_http_tts(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, false) { return r; }
    match st.db.get_http_tts(id) {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => api_error_response(StatusCode::NOT_FOUND, "not_found", "未找到配置", &headers),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn save_http_tts(State(st): State<AppState>, headers: HeaderMap, Json(tts): Json<HttpTts>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    if tts.name.trim().is_empty() { return api_error_raw(StatusCode::BAD_REQUEST, "invalid_name", "名称不能为空"); }
    if tts.url.trim().is_empty() { return api_error_raw(StatusCode::BAD_REQUEST, "invalid_url", "URL 不能为空"); }
    match st.db.save_http_tts(&tts) { Ok(saved) => Json(saved).into_response(), Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()) }
}

async fn delete_http_tts(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.delete_http_tts(id) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => api_error_response(StatusCode::NOT_FOUND, "not_found", "未找到配置", &headers),
        Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()),
    }
}

async fn import_http_tts(State(st): State<AppState>, headers: HeaderMap, Json(list): Json<Vec<HttpTts>>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.db.import_http_tts(&list) { Ok(res) => Json(res).into_response(), Err(e) => api_error_raw(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e.to_string()) }
}

async fn test_http_tts(State(st): State<AppState>, headers: HeaderMap, Json(req): Json<HttpTtsTestRequest>) -> Response {
    if let Err(r) = st.auth.require_session(&headers, true) { return r; }
    match st.tts.http_tts.synthesize(&req.tts, &req.text, req.speed, &req.voice, 1.0).await {
        Ok((bytes, ct, _)) => Response::builder().status(StatusCode::OK).header(CONTENT_TYPE, ct).body(Body::from(bytes)).unwrap(),
        Err(e) => api_error_raw(StatusCode::BAD_REQUEST, "tts_test_failed", e),
    }
}
