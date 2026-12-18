use crate::atomic_store::{
    book_cache_folder, book_cache_hash, chapter_cache_folder, chapter_cache_hash,
    segment_file_name, sha256_hex, sha256_str, AtomicFileStore,
};
use crate::book_kind::BookKind;
use crate::db::{now_ms, Database};
use crate::illustration_markup::urls_in;
use crate::js_sandbox::BookContext;
use crate::models::{
    AudioCacheRecord, AudioCacheStats, AudioChapterManifest, AudioPrefetchStatus, AudioTrack,
    AutoCacheRunResult, AutoCacheSettings, AutoCacheSettingsUpdate, CachedBookRequest, Chapter,
    IllustrationRecord, MangaCacheStats, MangaChapterManifest, MangaChapterRecord, MangaImageItem,
    MangaImageRecord, MangaPrefetchStatus,
};
use crate::network_security;
use crate::rule_runner::{RuleRunner, IS_BACKGROUND_FETCH};
use crate::services::media_bytes::{
    decompress_gzip_if_needed, detect_image_content_type, looks_like_image, probe_image_size,
    validate_audio_bytes, MAX_AUDIO_BYTES, MAX_IMAGE_BYTES,
};
use dashmap::DashMap;
use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, Semaphore};

const TOUCH_INTERVAL_MS: i64 = 10 * 60 * 1000;
const ABANDONED_MS: i64 = 14 * 24 * 60 * 60 * 1000;
const HIGH_WATER_RATIO: f64 = 0.90;
const LOW_WATER_RATIO: f64 = 0.75;
const MANGA_WINDOW_CH: i32 = 15;
const MANGA_HISTORY_GAP: i32 = 10;
const AUDIO_WINDOW_CH: i32 = 5;
const AUDIO_HISTORY_GAP: i32 = 5;
const MAX_CHAPTER_BYTES: usize = 2 * 1024 * 1024;
const MAX_ILLUSTRATIONS_PER_CHAPTER: usize = 20;
const MAX_AHEAD: i32 = 2000;

#[derive(Clone)]
pub struct CachePathPlanner {
    pub db: Database,
    books: Arc<DashMap<String, String>>,
    chapters: Arc<DashMap<String, String>>,
}

impl CachePathPlanner {
    pub fn new(db: Database) -> Self {
        Self {
            db,
            books: Arc::new(DashMap::new()),
            chapters: Arc::new(DashMap::new()),
        }
    }

    pub fn directory(&self, source_id: &str, book_url: &str, chapter_url: &str, chapter_index: i32) -> String {
        let bk_key = format!("{source_id}\n{book_url}");
        let bfolder = if let Some(v) = self.books.get(&bk_key) {
            v.value().clone()
        } else {
            let name = self.db.cache_book_name(source_id, book_url);
            let f = book_cache_folder(name.as_deref(), source_id, book_url);
            if self.books.len() >= 4096 { self.books.clear(); }
            self.books.insert(bk_key, f.clone());
            f
        };
        let ch_key = format!("{source_id}\n{book_url}\n{chapter_url}");
        let cfolder = if let Some(v) = self.chapters.get(&ch_key) {
            v.value().clone()
        } else {
            let title = self.db.cache_chapter_title(source_id, book_url, chapter_url, chapter_index);
            let f = chapter_cache_folder(title.as_deref(), source_id, book_url, chapter_url);
            if self.chapters.len() >= 4096 { self.chapters.clear(); }
            self.chapters.insert(ch_key, f.clone());
            f
        };
        format!("{bfolder}/{cfolder}")
    }
}

pub fn url_hash(source_id: &str, url: &str) -> String {
    sha256_str(&format!("{source_id}\n{}", url.trim()))
}

// ==================== Manga Image & Illustration Cache + Fetcher ====================

#[derive(Clone)]
pub struct ImageCacheService {
    pub db: Database,
    pub comic_store: Arc<AtomicFileStore>,
    pub illus_store: Arc<AtomicFileStore>,
    pub planner: CachePathPlanner,
    pub client: reqwest::Client,
    pub fetch_sem: Arc<Semaphore>,
    pub quota_bytes: u64,
    pub gc_enabled: bool,
}

impl ImageCacheService {
    pub fn new(
        db: Database,
        comic_dir: PathBuf,
        illus_dir: PathBuf,
        quota_bytes: u64,
        max_fetches: usize,
        gc_enabled: bool,
    ) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(25))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("image client");
        Self {
            planner: CachePathPlanner::new(db.clone()),
            db,
            comic_store: Arc::new(AtomicFileStore::new(comic_dir)),
            illus_store: Arc::new(AtomicFileStore::new(illus_dir)),
            client,
            fetch_sem: Arc::new(Semaphore::new(max_fetches.max(1))),
            quota_bytes,
            gc_enabled,
        }
    }

    pub fn locate_manga_image(&self, rec: &MangaImageRecord) -> Option<PathBuf> {
        if !rec.file_path.is_empty() {
            if let Some(p) = self.comic_store.resolve_opt(&rec.file_path) {
                if p.is_file() { return Some(p); }
            }
        }
        let bh = book_cache_hash(&rec.source_id, &rec.book_url);
        let ch = chapter_cache_hash(&rec.source_id, &rec.book_url, &rec.chapter_url);
        if let Some(p) = self.comic_store.find_by_name_free(&bh, &ch, rec.segment_index) {
            if let Some(rel) = self.comic_store.relative_of(&p) {
                let _ = self.db.update_manga_image_file_path(&rec.url_hash, &rel);
            }
            return Some(p);
        }
        None
    }

    pub fn locate_illustration(&self, rec: &IllustrationRecord) -> Option<PathBuf> {
        if !rec.file_path.is_empty() {
            if let Some(p) = self.illus_store.resolve_opt(&rec.file_path) {
                if p.is_file() { return Some(p); }
            }
        }
        let bh = book_cache_hash(&rec.source_id, &rec.book_url);
        let ch = chapter_cache_hash(&rec.source_id, &rec.book_url, &rec.chapter_url);
        if let Some(p) = self.illus_store.find_by_name_free(&bh, &ch, rec.segment_index) {
            if let Some(rel) = self.illus_store.relative_of(&p) {
                let _ = self.db.update_illustration_file_path(&rec.url_hash, &rel);
            }
            return Some(p);
        }
        None
    }

    pub async fn fetch_image_bytes(
        &self,
        url: &str,
        referer: Option<&str>,
        headers: &[(String, String)],
    ) -> Result<(Vec<u8>, String, Option<(i32, i32)>), String> {
        let _permit = self.fetch_sem.acquire().await.map_err(|e| e.to_string())?;
        let mut last_err = String::new();
        for attempt in 0..2 {
            match self.fetch_image_once(url, referer, headers).await {
                Ok(v) => return Ok(v),
                Err(e) => {
                    last_err = e;
                    if attempt == 0 { continue; }
                }
            }
        }
        Err(last_err)
    }

    async fn fetch_image_once(
        &self,
        url: &str,
        referer: Option<&str>,
        headers: &[(String, String)],
    ) -> Result<(Vec<u8>, String, Option<(i32, i32)>), String> {
        let mut cur = network_security::resolve_and_validate_safe_http_target(url, "图片")?;
        for _ in 0..=4 {
            let mut hmap = HeaderMap::new();
            hmap.insert(reqwest::header::USER_AGENT, HeaderValue::from_static("LegadoServer/0.1"));
            if let Some(r) = referer.filter(|s| !s.trim().is_empty()) {
                if let Ok(hv) = HeaderValue::from_str(r) {
                    hmap.insert(reqwest::header::REFERER, hv);
                }
            }
            for (k, v) in headers {
                if k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("content-length") {
                    continue;
                }
                if let (Ok(hn), Ok(hv)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
                    hmap.insert(hn, hv);
                }
            }
            let resp = self.client.get(cur.clone()).headers(hmap).send().await.map_err(|e| e.to_string())?;
            if resp.status().is_redirection() {
                if let Some(loc) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()) {
                    let next = cur.join(&crate::url_encoding::encode_illegal_url_chars(loc.trim())).map_err(|e| e.to_string())?;
                    network_security::validate_safe_http_url(&next, "图片")?;
                    cur = next;
                    continue;
                }
            }
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status().as_u16()));
            }
            let mut buf = Vec::new();
            let mut stream = resp.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let c = chunk.map_err(|e| e.to_string())?;
                if buf.len() + c.len() > MAX_IMAGE_BYTES {
                    return Err("图片超出 5 MiB 限制".into());
                }
                buf.extend_from_slice(&c);
            }
            let raw = decompress_gzip_if_needed(&buf, MAX_IMAGE_BYTES);
            if !looks_like_image(&raw) {
                return Err("上游响应不是有效图片".into());
            }
            let ct = detect_image_content_type(&raw).unwrap_or("image/jpeg").to_string();
            let dims = probe_image_size(&raw);
            return Ok((raw, ct, dims));
        }
        Err("图片重定向过多".into())
    }

    pub async fn ensure_manga_image(
        &self,
        rec: &MangaImageRecord,
        headers: &[(String, String)],
    ) -> Result<(PathBuf, String, String), String> {
        if rec.state == "ready" {
            if let Some(p) = self.locate_manga_image(rec) {
                if now_ms() - rec.last_access_at > TOUCH_INTERVAL_MS {
                    let _ = self.db.touch_manga_image(&rec.url_hash);
                }
                return Ok((p, rec.content_type.clone(), rec.cache_key.clone()));
            }
        }
        let (bytes, ct, dims) = match self.fetch_image_bytes(&rec.upstream_url, Some(&rec.chapter_url), headers).await {
            Ok(v) => v,
            Err(e) => {
                let _ = self.db.mark_manga_image_failed(&rec.url_hash, &e);
                return Err(e);
            }
        };
        let ck = sha256_hex(&bytes);
        let dir = self.planner.directory(&rec.source_id, &rec.book_url, &rec.chapter_url, rec.chapter_index);
        let rel = format!("{dir}/{}", segment_file_name(rec.segment_index, Some(&ct)));
        let path = self.comic_store.write(&rel, &bytes)?;
        let mut updated = rec.clone();
        updated.cache_key = ck.clone();
        updated.content_type = ct.clone();
        updated.byte_size = bytes.len() as i64;
        updated.width = dims.map(|d| d.0);
        updated.height = dims.map(|d| d.1);
        updated.state = "ready".into();
        updated.last_error = None;
        updated.file_path = rel;
        let _ = self.db.record_manga_image(&updated);
        Ok((path, ct, ck))
    }

    pub async fn ensure_illustration(
        &self,
        source_id: &str,
        book_url: &str,
        chapter_url: &str,
        chapter_index: i32,
        upstream_url: &str,
        headers: &[(String, String)],
    ) -> Result<(PathBuf, String, String), String> {
        let uh = url_hash(source_id, upstream_url);
        let rec = match self.db.find_illustration_by_url_hash(&uh).ok().flatten() {
            Some(r) => r,
            None => {
                let now = now_ms();
                let new_rec = IllustrationRecord {
                    url_hash: uh.clone(),
                    source_id: source_id.to_string(),
                    book_url: book_url.to_string(),
                    chapter_url: chapter_url.to_string(),
                    upstream_url: upstream_url.to_string(),
                    chapter_index,
                    segment_index: 0,
                    content_type: String::new(),
                    byte_size: 0,
                    cache_key: String::new(),
                    state: "pending".into(),
                    created_at: now,
                    last_access_at: now,
                    file_path: String::new(),
                };
                let _ = self.db.insert_illustration_rows(&[new_rec.clone()]);
                new_rec
            }
        };
        if rec.state == "ready" {
            if let Some(p) = self.locate_illustration(&rec) {
                return Ok((p, rec.content_type, rec.cache_key));
            }
        }
        let (bytes, ct, _) = self.fetch_image_bytes(upstream_url, Some(chapter_url), headers).await?;
        let ck = sha256_hex(&bytes);
        let dir = self.planner.directory(source_id, book_url, chapter_url, rec.chapter_index);
        let rel = format!("{dir}/{}", segment_file_name(rec.segment_index, Some(&ct)));
        let path = self.illus_store.write(&rel, &bytes)?;
        let mut updated = rec;
        updated.content_type = ct.clone();
        updated.byte_size = bytes.len() as i64;
        updated.cache_key = ck.clone();
        updated.state = "ready".into();
        updated.file_path = rel;
        let _ = self.db.record_illustration(&updated);
        Ok((path, ct, ck))
    }

    pub fn register_chapter_illustrations(
        &self,
        source_id: &str,
        book_url: &str,
        chapter_url: &str,
        chapter_index: i32,
        content: &str,
    ) -> Vec<String> {
        let urls = urls_in(content);
        if urls.is_empty() {
            return urls;
        }
        let now = now_ms();
        let rows: Vec<IllustrationRecord> = urls
            .iter()
            .enumerate()
            .map(|(i, u)| IllustrationRecord {
                url_hash: url_hash(source_id, u),
                source_id: source_id.to_string(),
                book_url: book_url.to_string(),
                chapter_url: chapter_url.to_string(),
                upstream_url: u.clone(),
                chapter_index,
                segment_index: i as i32,
                content_type: String::new(),
                byte_size: 0,
                cache_key: String::new(),
                state: "pending".into(),
                created_at: now,
                last_access_at: now,
                file_path: String::new(),
            })
            .collect();
        let _ = self.db.insert_illustration_rows(&rows);
        urls
    }

    pub fn stats(&self) -> MangaCacheStats {
        MangaCacheStats {
            total_bytes: self.db.sum_manga_image_bytes().unwrap_or(0),
            quota_bytes: self.quota_bytes as i64,
            image_count: self.db.count_manga_images().unwrap_or(0),
            disk_bytes: self.comic_store.total_bytes() as i64,
            books: self.db.manga_cache_stats_by_book().unwrap_or_default(),
        }
    }

    pub fn delete_book_comics(&self, source_id: &str, book_url: &str) {
        for rec in self.db.list_manga_images_by_book(source_id, book_url).unwrap_or_default() {
            if !rec.file_path.is_empty() {
                let _ = self.comic_store.delete(&rec.file_path);
            }
        }
        let _ = self.db.delete_manga_image_rows_by_book(source_id, book_url);
        let _ = self.db.delete_manga_chapters(source_id, book_url);
    }

    pub fn delete_book_illustrations(&self, source_id: &str, book_url: &str) {
        for rec in self.db.list_illustrations_by_book(source_id, book_url).unwrap_or_default() {
            if !rec.file_path.is_empty() {
                let _ = self.illus_store.delete(&rec.file_path);
            }
        }
        let _ = self.db.delete_illustration_rows_by_book(source_id, book_url);
    }

    pub fn run_gc(&self, force: bool) -> usize {
        if !self.gc_enabled {
            return 0;
        }
        let high = (self.quota_bytes as f64 * HIGH_WATER_RATIO) as i64;
        let low = (self.quota_bytes as f64 * LOW_WATER_RATIO) as i64;
        let mut used = self.comic_store.total_bytes() as i64;
        if used == 0 {
            used = self.db.sum_manga_image_bytes().unwrap_or(0);
        }
        if !force && used <= high {
            return 0;
        }
        let pinned = self.db.list_pinned_manga_books().unwrap_or_default();
        let anchors = self.db.list_reading_anchors().unwrap_or_default();
        let now = now_ms();
        let mut evicted = 0usize;

        for _ in 0..200 {
            if used <= low { break; }
            let batch = self.db.list_manga_images_by_last_access(1000).unwrap_or_default();
            if batch.is_empty() { break; }
            let mut tier1 = Vec::new();
            let mut tier2 = Vec::new();
            for row in batch {
                let key = (row.source_id.clone(), row.book_url.clone());
                if pinned.contains(&key) { continue; }
                let anchor = anchors.get(&key);
                if let Some(a) = anchor {
                    if row.chapter_index >= a.chapter_index && row.chapter_index <= a.chapter_index + MANGA_WINDOW_CH {
                        continue;
                    }
                    if row.chapter_index < a.chapter_index - MANGA_HISTORY_GAP {
                        let toc_sz = read_cached_toc(&self.db, &row.source_id, &row.book_url)
                            .map(|c| c.len() as f64)
                            .unwrap_or(0.0);
                        if toc_sz > 0.0 && ((a.chapter_index as f64 + a.scroll_position.clamp(0.0, 1.0)) / toc_sz) >= 0.80 {
                            tier1.push(row);
                            continue;
                        }
                    }
                }
                let on_shelf = self.db.shelf_has_book(&row.source_id, &row.book_url).unwrap_or(false);
                if !on_shelf || (now - row.last_access_at > ABANDONED_MS) {
                    tier2.push(row);
                }
            }
            let mut victims = Vec::new();
            for row in tier1.into_iter().chain(tier2.into_iter()) {
                if used <= low { break; }
                used = (used - row.byte_size).max(0);
                victims.push(row);
            }
            if victims.is_empty() { break; }
            let hashes: Vec<String> = victims.iter().map(|v| v.url_hash.clone()).collect();
            let _ = self.db.delete_manga_image_rows(&hashes);
            for v in &victims {
                if !v.file_path.is_empty() {
                    let _ = self.comic_store.delete(&v.file_path);
                }
            }
            evicted += victims.len();
        }
        evicted
    }
}

// ==================== Audio Cache & Fetcher ====================

#[derive(Clone)]
pub struct AudioCacheService {
    pub db: Database,
    pub store: Arc<AtomicFileStore>,
    pub planner: CachePathPlanner,
    pub client: reqwest::Client,
    pub global_sem: Arc<Semaphore>,
    host_sems: Arc<DashMap<String, Arc<Semaphore>>>,
    pub quota_bytes: u64,
    pub gc_enabled: bool,
}

impl AudioCacheService {
    pub fn new(db: Database, audio_dir: PathBuf, quota_bytes: u64, max_fetches: usize, gc_enabled: bool) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("audio client");
        Self {
            planner: CachePathPlanner::new(db.clone()),
            db,
            store: Arc::new(AtomicFileStore::new(audio_dir)),
            client,
            global_sem: Arc::new(Semaphore::new(max_fetches.max(1))),
            host_sems: Arc::new(DashMap::new()),
            quota_bytes,
            gc_enabled,
        }
    }

    pub fn locate(&self, rec: &AudioCacheRecord) -> Option<PathBuf> {
        if !rec.file_path.is_empty() {
            if let Some(p) = self.store.resolve_opt(&rec.file_path) {
                if p.is_file() { return Some(p); }
            }
        }
        let bh = book_cache_hash(&rec.source_id, &rec.book_url);
        let ch = chapter_cache_hash(&rec.source_id, &rec.book_url, &rec.chapter_url);
        if let Some(p) = self.store.find_by_name_free(&bh, &ch, rec.segment_index) {
            if let Some(rel) = self.store.relative_of(&p) {
                let _ = self.db.update_audio_file_path(&rec.cache_key, &rel);
            }
            return Some(p);
        }
        None
    }

    pub async fn ensure_track(
        &self,
        rec: &AudioCacheRecord,
        media_headers: &[(String, String)],
    ) -> Result<(PathBuf, String), String> {
        if rec.state == "ready" {
            if let Some(p) = self.locate(rec) {
                if now_ms() - rec.last_access_at > TOUCH_INTERVAL_MS {
                    let _ = self.db.touch_audio(&rec.cache_key);
                }
                return Ok((p, rec.content_type.clone()));
            }
        }
        let _g = self.global_sem.acquire().await.map_err(|e| e.to_string())?;
        let host = url::Url::parse(&rec.upstream_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .unwrap_or_else(|| "default".into());
        let hsem = self
            .host_sems
            .entry(host)
            .or_insert_with(|| Arc::new(Semaphore::new(1)))
            .clone();
        let _h = hsem.acquire().await.map_err(|e| e.to_string())?;

        let mut merged_headers = media_headers.to_vec();
        if let Some(hj) = rec.headers_json.as_deref() {
            if let Ok(serde_json::Value::Object(obj)) = serde_json::from_str::<serde_json::Value>(hj) {
                for (k, v) in obj {
                    if let Some(s) = v.as_str() {
                        merged_headers.push((k, s.to_string()));
                    }
                }
            }
        }

        let res = self.download_audio_stream(rec, &merged_headers).await;
        match res {
            Ok((path, ct, byte_size, rel)) => {
                let mut updated = rec.clone();
                updated.content_type = ct.clone();
                updated.byte_size = byte_size as i64;
                updated.state = "ready".into();
                updated.last_error = None;
                updated.file_path = rel;
                let _ = self.db.record_audio_track(&updated);
                Ok((path, ct))
            }
            Err(e) => {
                let _ = self.db.mark_audio_failed(&rec.cache_key, &e);
                Err(e)
            }
        }
    }

    async fn download_audio_stream(
        &self,
        rec: &AudioCacheRecord,
        headers: &[(String, String)],
    ) -> Result<(PathBuf, String, u64, String), String> {
        let mut cur = network_security::resolve_and_validate_safe_http_target(&rec.upstream_url, "音频")?;
        for _ in 0..=4 {
            let mut hmap = HeaderMap::new();
            hmap.insert(reqwest::header::USER_AGENT, HeaderValue::from_static("LegadoServer/0.1"));
            hmap.insert(reqwest::header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
            if let Ok(hv) = HeaderValue::from_str(&rec.chapter_url) {
                hmap.insert(reqwest::header::REFERER, hv);
            }
            for (k, v) in headers {
                if matches!(
                    k.to_ascii_lowercase().as_str(),
                    "connection" | "content-length" | "expect" | "host" | "upgrade" | "accept-encoding"
                ) {
                    continue;
                }
                if let (Ok(hn), Ok(hv)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
                    hmap.insert(hn, hv);
                }
            }
            let resp = self.client.get(cur.clone()).headers(hmap).send().await.map_err(|e| e.to_string())?;
            if resp.status().is_redirection() {
                if let Some(loc) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()) {
                    let next = cur.join(&crate::url_encoding::encode_illegal_url_chars(loc.trim())).map_err(|e| e.to_string())?;
                    network_security::validate_safe_http_url(&next, "音频")?;
                    cur = next;
                    continue;
                }
            }
            if !resp.status().is_success() {
                return Err(format!("音频上游返回 HTTP {}", resp.status().as_u16()));
            }
            if let Some(cl) = resp.content_length() {
                if cl > MAX_AUDIO_BYTES {
                    return Err("音频单段体积超出 200 MiB 上限".into());
                }
            }
            let declared_ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(String::from);

            let dir = self.planner.directory(&rec.source_id, &rec.book_url, &rec.chapter_url, rec.chapter_index);
            let (tmp_path, rel_dir) = self.store.stage_temp_path(&dir)?;
            let mut file = tokio::fs::File::create(&tmp_path).await.map_err(|e| e.to_string())?;
            let mut stream = resp.bytes_stream();
            let mut head = Vec::with_capacity(4096);
            let mut written = 0u64;
            while let Some(chunk) = stream.next().await {
                let c = match chunk {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = fs::remove_file(&tmp_path);
                        return Err(e.to_string());
                    }
                };
                written += c.len() as u64;
                if written > MAX_AUDIO_BYTES {
                    let _ = fs::remove_file(&tmp_path);
                    return Err("音频流超出 200 MiB 上限".into());
                }
                if head.len() < 4096 {
                    let take = (4096 - head.len()).min(c.len());
                    head.extend_from_slice(&c[..take]);
                }
                if let Err(e) = file.write_all(&c).await {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(e.to_string());
                }
            }
            let _ = file.flush().await;
            drop(file);

            let ct = match validate_audio_bytes(&head, declared_ct.as_deref()) {
                Ok(v) => v,
                Err(e) => {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(e);
                }
            };
            let fname = segment_file_name(rec.segment_index, Some(&ct));
            let rel = self.store.commit_temp(&tmp_path, &rel_dir, &fname)?;
            let final_path = self.store.resolve(&rel)?;
            return Ok((final_path, ct, written, rel));
        }
        Err("音频重定向过多".into())
    }

    pub fn stats(&self) -> AudioCacheStats {
        AudioCacheStats {
            total_bytes: self.db.sum_audio_bytes().unwrap_or(0),
            quota_bytes: self.quota_bytes as i64,
            track_count: self.db.count_audio_tracks().unwrap_or(0),
            disk_bytes: self.store.total_bytes() as i64,
            books: self.db.audio_cache_stats_by_book().unwrap_or_default(),
        }
    }

    pub fn delete_book(&self, source_id: &str, book_url: &str) {
        for rec in self.db.list_audio_by_book(source_id, book_url).unwrap_or_default() {
            if !rec.file_path.is_empty() {
                let _ = self.store.delete(&rec.file_path);
            }
        }
        let _ = self.db.delete_audio_rows_by_book(source_id, book_url);
    }

    pub fn run_gc(&self, force: bool) -> usize {
        if !self.gc_enabled { return 0; }
        let high = (self.quota_bytes as f64 * HIGH_WATER_RATIO) as i64;
        let low = (self.quota_bytes as f64 * LOW_WATER_RATIO) as i64;
        let mut used = self.store.total_bytes() as i64;
        if used == 0 { used = self.db.sum_audio_bytes().unwrap_or(0); }
        if !force && used <= high { return 0; }

        let pinned = self.db.list_pinned_audio_books().unwrap_or_default();
        let anchors = self.db.list_reading_anchors().unwrap_or_default();
        let now = now_ms();
        let mut evicted = 0usize;

        for _ in 0..200 {
            if used <= low { break; }
            let batch = self.db.list_audio_by_last_access(500).unwrap_or_default();
            if batch.is_empty() { break; }
            let mut tier1 = Vec::new();
            let mut tier2 = Vec::new();
            for row in batch {
                let key = (row.source_id.clone(), row.book_url.clone());
                if pinned.contains(&key) { continue; }
                if let Some(a) = anchors.get(&key) {
                    if row.chapter_index >= a.chapter_index && row.chapter_index <= a.chapter_index + AUDIO_WINDOW_CH {
                        continue;
                    }
                    if row.chapter_index < a.chapter_index - AUDIO_HISTORY_GAP {
                        let toc_sz = read_cached_toc(&self.db, &row.source_id, &row.book_url)
                            .map(|c| c.len() as f64)
                            .unwrap_or(0.0);
                        if toc_sz > 0.0 && row.duration_ms > 0 {
                            let pos_ratio = a.position_ms.unwrap_or(0) as f64 / row.duration_ms as f64;
                            if ((a.chapter_index as f64 + pos_ratio.clamp(0.0, 1.0)) / toc_sz) >= 0.80 {
                                tier1.push(row);
                                continue;
                            }
                        }
                    }
                }
                let on_shelf = self.db.shelf_has_book(&row.source_id, &row.book_url).unwrap_or(false);
                if !on_shelf || (now - row.last_access_at > ABANDONED_MS) {
                    tier2.push(row);
                }
            }
            let mut victims = Vec::new();
            for row in tier1.into_iter().chain(tier2.into_iter()) {
                if used <= low { break; }
                used = (used - row.byte_size).max(0);
                victims.push(row);
            }
            if victims.is_empty() { break; }
            let keys: Vec<String> = victims.iter().map(|v| v.cache_key.clone()).collect();
            let _ = self.db.delete_audio_rows(&keys);
            for v in &victims {
                if !v.file_path.is_empty() {
                    let _ = self.store.delete(&v.file_path);
                }
            }
            evicted += victims.len();
        }
        evicted
    }
}

// ==================== Prefetch TOC Helper ====================

pub fn read_cached_toc_with_age(db: &Database, source_id: &str, book_url: &str) -> Option<(Vec<Chapter>, i64)> {
    if let Ok(Some((chs, age))) = db.get_toc_cache_with_age(source_id, book_url) {
        if !chs.is_empty() { return Some((chs, age)); }
    }
    let alt = format!("{}/toc", book_url.trim_end_matches("/toc"));
    if let Ok(Some((chs, age))) = db.get_toc_cache_with_age(source_id, &alt) {
        if !chs.is_empty() { return Some((chs, age)); }
    }
    if let Ok(Some(shelf)) = db.get_shelf_book(source_id, book_url) {
        if !shelf.toc_url.is_empty() && shelf.toc_url != book_url {
            if let Ok(Some((chs, age))) = db.get_toc_cache_with_age(source_id, &shelf.toc_url) {
                if !chs.is_empty() { return Some((chs, age)); }
            }
        }
    }
    None
}

pub fn read_cached_toc(db: &Database, source_id: &str, book_url: &str) -> Option<Vec<Chapter>> {
    read_cached_toc_with_age(db, source_id, book_url).map(|(chs, _)| chs)
}

pub async fn resolve_book_chapters(
    db: &Database,
    runner: &RuleRunner,
    source_id: &str,
    book_url: &str,
    toc_hint: Option<&str>,
) -> Result<Vec<Chapter>, String> {
    if let Some(chs) = read_cached_toc(db, source_id, book_url) {
        return Ok(chs);
    }
    let src = db
        .get_source(source_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("书源不存在: {source_id}"))?;
    let book_ctx = BookContext::from_db(db, source_id, book_url);

    let mut urls_to_try = Vec::new();
    if let Some(h) = toc_hint.filter(|s| !s.trim().is_empty()) {
        urls_to_try.push(h.to_string());
    }
    if let Ok(Some(shelf)) = db.get_shelf_book(source_id, book_url) {
        if !shelf.toc_url.is_empty() && !urls_to_try.contains(&shelf.toc_url) {
            urls_to_try.push(shelf.toc_url);
        }
    }
    if !urls_to_try.iter().any(|u| u == book_url) {
        urls_to_try.push(book_url.to_string());
    }
    for u in &urls_to_try {
        if let Ok(chs) = runner.chapters(&src.json, u, Some(book_ctx.clone())).await {
            if !chs.is_empty() {
                let _ = db.save_toc_cache(source_id, u, &chs);
                let _ = db.save_toc_cache(source_id, book_url, &chs);
                return Ok(chs);
            }
        }
    }
    // Fallback via details -> tocUrl
    if let Ok(det) = runner.details(&src.json, book_url, Some(book_ctx.clone())).await {
        if let Ok(chs) = runner.chapters(&src.json, &det.toc_url, Some(book_ctx)).await {
            if !chs.is_empty() {
                let _ = db.save_toc_cache(source_id, &det.toc_url, &chs);
                let _ = db.save_toc_cache(source_id, book_url, &chs);
                return Ok(chs);
            }
        }
    }
    Err("未能获取到书籍目录".into())
}

// ==================== Novel BookCacheService ====================

fn effective_cache_span(req: &CachedBookRequest) -> (usize, usize) {
    let start = req.start_index.unwrap_or(0).max(0) as usize;
    let end = if let Some(ei) = req.end_index {
        ((ei + 1).max(0) as usize).max(start)
    } else if let Some(cnt) = req.count {
        start.saturating_add(cnt.max(0) as usize)
    } else {
        start.saturating_add(5)
    };
    (start, end)
}

fn merge_cache_requests(existing: &CachedBookRequest, incoming: CachedBookRequest) -> CachedBookRequest {
    let (s1, e1) = effective_cache_span(existing);
    let (s2, e2) = effective_cache_span(&incoming);
    let merged_toc = if incoming.toc_url.trim().is_empty() {
        existing.toc_url.clone()
    } else {
        incoming.toc_url
    };
    CachedBookRequest {
        source_id: incoming.source_id,
        book_url: incoming.book_url,
        toc_url: merged_toc,
        start_index: Some(s1.min(s2) as i32),
        end_index: Some(e1.max(e2).saturating_sub(1) as i32),
        count: None,
    }
}

#[derive(Clone)]
pub struct BookCacheService {
    pub db: Database,
    pub runner: RuleRunner,
    pub image_cache: ImageCacheService,
    global_sem: Arc<Semaphore>,
    jobs: Arc<DashMap<String, tokio::task::AbortHandle>>,
    pending: Arc<DashMap<String, CachedBookRequest>>,
}

impl BookCacheService {
    pub fn new(db: Database, runner: RuleRunner, image_cache: ImageCacheService) -> Self {
        Self {
            db,
            runner,
            image_cache,
            global_sem: Arc::new(Semaphore::new(8)),
            jobs: Arc::new(DashMap::new()),
            pending: Arc::new(DashMap::new()),
        }
    }

    pub fn start_resume_pending(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            let pending = this.db.cache_requests().unwrap_or_default();
            for chunk in pending.chunks(3) {
                for req in chunk {
                    this.enqueue(req.clone());
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        });
    }

    pub fn enqueue(&self, req: CachedBookRequest) -> bool {
        if BookKind::is_local_ref(Some(&req.source_id), Some(&req.book_url))
            || req.book_url.starts_with("content://")
            || req.book_url.starts_with("file://")
        {
            return false;
        }
        let key = format!("{}\0{}", req.source_id, req.book_url);
        if self.jobs.contains_key(&key) {
            let merged = match self.pending.get(&key) {
                Some(prev) => merge_cache_requests(prev.value(), req),
                None => req,
            };
            self.pending.insert(key, merged);
            return true;
        }
        let this = self.clone();
        let k_clone = key.clone();
        let initial = req;
        let handle = tokio::spawn(IS_BACKGROUND_FETCH.scope(true, async move {
            let current = initial;
            loop {
                this.run_book_cache(current.clone()).await;
                this.jobs.remove(&k_clone);
                let Some((_, next)) = this.pending.remove(&k_clone) else {
                    break;
                };
                if !this.enqueue(next) {
                    break;
                }
                break;
            }
        }));
        self.jobs.insert(key, handle.abort_handle());
        true
    }

    pub fn cancel(&self, source_id: &str, book_url: &str) {
        let key = format!("{source_id}\0{book_url}");
        self.pending.remove(&key);
        if let Some((_, h)) = self.jobs.remove(&key) {
            h.abort();
            let _ = self.db.finish_book_cache(source_id, book_url, None, Some("已取消缓存"));
        }
    }

    async fn run_book_cache(&self, req: CachedBookRequest) {
        let src = match self.db.get_source(&req.source_id).ok().flatten() {
            Some(s) => s,
            None => {
                let _ = self.db.finish_book_cache(&req.source_id, &req.book_url, None, Some("书源不存在"));
                return;
            }
        };
        let chapters = match resolve_book_chapters(&self.db, &self.runner, &req.source_id, &req.book_url, Some(&req.toc_url)).await {
            Ok(c) if !c.is_empty() => c,
            Ok(_) => {
                let _ = self.db.finish_book_cache(&req.source_id, &req.book_url, None, Some("目录为空"));
                return;
            }
            Err(e) => {
                let _ = self.db.finish_book_cache(&req.source_id, &req.book_url, None, Some(&e));
                return;
            }
        };
        let total_chapters = chapters.len() as i32;
        let start = req.start_index.unwrap_or(0).max(0) as usize;
        // 自动缓存（上架/调度器，count=None 且 end_index=None）默认只预取 5 章，
        // 避免对正版站点造成突发请求触发反爬；用户手动“全本缓存”由接口层归一化为显式范围，不受此上限影响。
        let effective_count = req.count.or_else(|| {
            if req.end_index.is_some() {
                None
            } else {
                Some(5)
            }
        });
        let end_exc = if let Some(ei) = req.end_index {
            ((ei + 1).max(0) as usize).min(chapters.len())
        } else if let Some(cnt) = effective_count {
            (start + cnt.max(0) as usize).min(chapters.len())
        } else {
            chapters.len()
        };
        let mut already = self.db.cached_chapter_urls(&req.source_id, &req.book_url).unwrap_or_default();
        // 旧缓存里的试读/登录墙残留不能算“已缓存”，否则会永久跳过、圆点与可读正文不一致。
        for (url, content) in self.db.short_cached_chapter_contents(&req.source_id, &req.book_url).unwrap_or_default() {
            if crate::content_processor::is_locked_preview_content(&content) {
                let _ = self.db.delete_book_content_cache_entry(&req.source_id, &req.book_url, &url);
                already.remove(&url);
            }
        }
        let todo: Vec<Chapter> = chapters
            .iter()
            .skip(start)
            .take(end_exc.saturating_sub(start))
            .filter(|c| !already.contains(&c.url))
            .cloned()
            .collect();
        let _ = self.db.begin_book_cache(
            &req.source_id,
            &req.book_url,
            total_chapters,
            Some(start as i32),
            Some(end_exc as i32),
        );

        let book_name = self.db.cache_book_name(&req.source_id, &req.book_url);
        let book_ctx = BookContext::from_db(&self.db, &req.source_id, &req.book_url);
        let media_hdrs = self.runner.media_headers(&src.json, &src.id);
        let mut cached_now = already
            .iter()
            .filter(|u| chapters.iter().any(|c| c.url == **u))
            .count() as i32;
        let mut failures = 0i32;
        let mut first_error: Option<String> = None;
        let mut last_progress_write = now_ms();

        let chunk_sz = if self.runner.webview_fetch_cmd.is_some() { 1 } else { 4 };
        for batch in todo.chunks(chunk_sz) {
            while self.runner.webview_worker.interactive_waiters.load(std::sync::atomic::Ordering::Relaxed) > 0 {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            let futs = batch.iter().map(|ch| {
                let runner = self.runner.clone();
                let sem = self.global_sem.clone();
                let src_json = src.json.clone();
                let bn = book_name.clone();
                let bctx = book_ctx.clone();
                let ch = ch.clone();
                async move {
                    let _permit = sem.acquire().await.ok();
                    let res = runner.content(&src_json, &ch.url, bn.as_deref(), Some(bctx)).await;
                    (ch, res)
                }
            });
            let results = futures::future::join_all(futs).await;
            for (ch, res) in results {
                match res {
                    Ok(content) => {
                        if crate::content_processor::is_locked_preview_content(&content.content) {
                            failures += 1;
                            if first_error.is_none() {
                                first_error = Some("该章节仅返回试读/登录墙内容，请重新登录书源".into());
                            }
                            let _ = self.db.set_source_login_expired(&req.source_id, true);
                            continue;
                        }
                        if content.content.len() > MAX_CHAPTER_BYTES {
                            failures += 1;
                            if first_error.is_none() {
                                first_error = Some("单章正文超出 2 MiB".into());
                            }
                            continue;
                        }
                        let _ = self.db.cache_book_content(&req.source_id, &req.book_url, &ch.url, &content);
                        let illus_urls = self.image_cache.register_chapter_illustrations(
                            &req.source_id,
                            &req.book_url,
                            &ch.url,
                            ch.index,
                            &content.content,
                        );
                        for u in illus_urls.into_iter().take(MAX_ILLUSTRATIONS_PER_CHAPTER) {
                            let _ = self
                                .image_cache
                                .ensure_illustration(&req.source_id, &req.book_url, &ch.url, ch.index, &u, &media_hdrs)
                                .await;
                        }
                        cached_now += 1;
                    }
                    Err(e) => {
                        failures += 1;
                        if first_error.is_none() {
                            first_error = Some(e.0);
                        }
                    }
                }
            }
            if now_ms() - last_progress_write >= 1000 {
                let _ = self.db.update_book_cache_progress(&req.source_id, &req.book_url, cached_now);
                last_progress_write = now_ms();
            }
            if first_error.as_deref().map(|e| e.contains("上游触发反爬")).unwrap_or(false) {
                // Stop hammering on WAF/captcha: continuing would burn the egress IP reputation
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let cached_after = self.db.cached_chapter_urls(&req.source_id, &req.book_url).unwrap_or_default();
        let mut missing_in_scope = 0usize;
        let mut first_missing_title: Option<String> = None;
        for ch in chapters.iter().skip(start).take(end_exc.saturating_sub(start)) {
            if !cached_after.contains(&ch.url) {
                missing_in_scope += 1;
                if first_missing_title.is_none() {
                    first_missing_title = Some(ch.title.clone());
                }
            }
        }
        let error_message = if failures > 0 {
            let reason = first_error.unwrap_or_else(|| "未知错误".into());
            Some(format!("{failures} 章未缓存（首条原因：{reason}）"))
        } else if missing_in_scope > 0 {
            Some(format!(
                "{missing_in_scope} 章未落库（首章：{}）",
                first_missing_title.unwrap_or_default()
            ))
        } else {
            None
        };
        let _ = self
            .db
            .finish_book_cache(&req.source_id, &req.book_url, Some(total_chapters), error_message.as_deref());
    }
}

// ==================== Manga & Audio Prefetch Services ====================

#[derive(Clone)]
pub struct MangaPrefetchService {
    pub db: Database,
    pub runner: RuleRunner,
    pub image_cache: ImageCacheService,
    pub enabled: bool,
    jobs: Arc<DashMap<String, tokio::task::AbortHandle>>,
    progress: Arc<DashMap<String, MangaPrefetchStatus>>,
}

impl MangaPrefetchService {
    pub fn new(db: Database, runner: RuleRunner, image_cache: ImageCacheService, enabled: bool) -> Self {
        Self {
            db,
            runner,
            image_cache,
            enabled,
            jobs: Arc::new(DashMap::new()),
            progress: Arc::new(DashMap::new()),
        }
    }

    pub async fn manifest(
        &self,
        source_id: &str,
        book_url: &str,
        chapter_url: &str,
        chapter_index: i32,
    ) -> Result<MangaChapterManifest, String> {
        let mut urls: Vec<String> = if let Ok(Some(ch_rec)) = self.db.get_manga_chapter(source_id, book_url, chapter_url) {
            serde_json::from_str(&ch_rec.images_json).unwrap_or_default()
        } else {
            Vec::new()
        };
        if urls.is_empty() {
            let src = self.db.get_source(source_id).map_err(|e| e.to_string())?.ok_or("书源不存在")?;
            let bctx = BookContext::from_db(&self.db, source_id, book_url);
            urls = self.runner.manga_images(&src.json, chapter_url, Some(bctx)).await.map_err(|e| e.0)?;
            let now = now_ms();
            let img_recs: Vec<MangaImageRecord> = urls
                .iter()
                .enumerate()
                .map(|(i, u)| MangaImageRecord {
                    url_hash: url_hash(source_id, u),
                    source_id: source_id.into(),
                    book_url: book_url.into(),
                    chapter_url: chapter_url.into(),
                    upstream_url: u.clone(),
                    cache_key: String::new(),
                    chapter_index,
                    segment_index: i as i32,
                    content_type: String::new(),
                    byte_size: 0,
                    width: None,
                    height: None,
                    state: "pending".into(),
                    last_error: None,
                    created_at: now,
                    last_access_at: now,
                    file_path: String::new(),
                })
                .collect();
            let _ = self.db.register_manga_images(&img_recs);
            let _ = self.db.save_manga_chapter(&MangaChapterRecord {
                source_id: source_id.into(),
                book_url: book_url.into(),
                chapter_url: chapter_url.into(),
                chapter_index,
                pinned: false,
                images_json: serde_json::to_string(&urls).unwrap_or_else(|_| "[]".into()),
                total: urls.len() as i32,
                ready: 0,
                skipped: 0,
                state: "pending".into(),
                last_error: None,
                created_at: now,
                updated_at: now,
            });
        }
        let rows = self.db.list_manga_images_for_chapter(source_id, book_url, chapter_url).unwrap_or_default();
        let row_map: HashMap<String, MangaImageRecord> = rows.into_iter().map(|r| (r.url_hash.clone(), r)).collect();
        let mut ready = 0i32;
        let mut items = Vec::with_capacity(urls.len());
        for (idx, u) in urls.iter().enumerate() {
            let uh = url_hash(source_id, u);
            let (status, w, h) = match row_map.get(&uh) {
                Some(r) if r.state == "ready" && self.image_cache.locate_manga_image(r).is_some() => {
                    ready += 1;
                    ("ready".to_string(), r.width, r.height)
                }
                Some(r) => (r.state.clone(), r.width, r.height),
                None => ("pending".to_string(), None, None),
            };
            items.push(MangaImageItem { index: idx as i32, key: uh, status, width: w, height: h });
        }
        let total = items.len() as i32;
        let state = if total > 0 && ready >= total { "ready" } else if ready > 0 { "partial" } else { "pending" };
        let _ = self.db.update_manga_chapter_progress(source_id, book_url, chapter_url, ready, total, state, None);
        let title = self.db.cache_chapter_title(source_id, book_url, chapter_url, chapter_index);
        Ok(MangaChapterManifest {
            source_id: source_id.into(),
            book_url: book_url.into(),
            chapter_url: chapter_url.into(),
            title,
            chapter_index,
            total,
            ready,
            state: state.into(),
            images: items,
        })
    }

    pub fn enqueue(&self, source_id: &str, book_url: &str, from_idx: i32, ahead: i32, pin: bool) -> i32 {
        if !self.enabled { return 0; }
        let span = ahead.clamp(0, MAX_AHEAD) + 1;
        let key = format!("{source_id}\n{book_url}");
        if pin {
            let _ = self.db.set_manga_book_pinned(source_id, book_url, true);
        }
        if let Some((_, old)) = self.jobs.remove(&key) {
            old.abort();
        }
        self.progress.insert(key.clone(), MangaPrefetchStatus {
            source_id: source_id.into(),
            book_url: book_url.into(),
            running: true,
            done: 0,
            planned: span,
            current_chapter_index: from_idx,
            done_images: 0,
            planned_images: 0,
            failed: 0,
            last_error: None,
        });
        let this = self.clone();
        let sid = source_id.to_string();
        let burl = book_url.to_string();
        let k_clone = key.clone();
        let handle = tokio::spawn(async move {
            this.run_prefetch(&sid, &burl, from_idx, span, pin).await;
            this.progress.remove(&k_clone);
            this.jobs.remove(&k_clone);
        });
        self.jobs.insert(key, handle.abort_handle());
        span
    }

    async fn run_prefetch(&self, source_id: &str, book_url: &str, from_idx: i32, span: i32, pin: bool) {
        let key = format!("{source_id}\n{book_url}");
        let Ok(chs) = resolve_book_chapters(&self.db, &self.runner, source_id, book_url, None).await else { return; };
        let Ok(Some(src)) = self.db.get_source(source_id) else { return; };
        let hdrs = self.runner.media_headers(&src.json, &src.id);
        let start = from_idx.max(0) as usize;
        let targets: Vec<Chapter> = chs.into_iter().skip(start).take(span as usize).collect();
        if let Some(mut st) = self.progress.get_mut(&key) {
            st.planned = targets.len() as i32;
        }
        for ch in targets {
            if let Some(mut st) = self.progress.get_mut(&key) {
                st.current_chapter_index = ch.index;
            }
            let Ok(m) = self.manifest(source_id, book_url, &ch.url, ch.index).await else {
                if let Some(mut st) = self.progress.get_mut(&key) { st.failed += 1; }
                continue;
            };
            if pin {
                let _ = self.db.set_manga_book_pinned(source_id, book_url, true);
            }
            let imgs = self.db.list_manga_images_for_chapter(source_id, book_url, &ch.url).unwrap_or_default();
            if let Some(mut st) = self.progress.get_mut(&key) {
                st.planned_images = imgs.len() as i32;
                st.done_images = m.ready;
            }
            for batch in imgs.chunks(3) {
                for rec in batch {
                    if rec.state == "ready" && self.image_cache.locate_manga_image(rec).is_some() {
                        continue;
                    }
                    match self.image_cache.ensure_manga_image(rec, &hdrs).await {
                        Ok(_) => {
                            if let Some(mut st) = self.progress.get_mut(&key) { st.done_images += 1; }
                        }
                        Err(e) => {
                            if let Some(mut st) = self.progress.get_mut(&key) {
                                st.failed += 1;
                                st.last_error = Some(e);
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            let _ = self.manifest(source_id, book_url, &ch.url, ch.index).await;
            if let Some(mut st) = self.progress.get_mut(&key) { st.done += 1; }
            self.image_cache.run_gc(false);
        }
    }

    pub fn cancel(&self, source_id: &str, book_url: &str) {
        let key = format!("{source_id}\n{book_url}");
        if let Some((_, h)) = self.jobs.remove(&key) { h.abort(); }
        self.progress.remove(&key);
    }

    pub fn active_statuses(&self) -> Vec<MangaPrefetchStatus> {
        self.progress.iter().map(|e| e.value().clone()).collect()
    }

    pub fn running_keys(&self) -> HashSet<(String, String)> {
        self.progress
            .iter()
            .map(|e| (e.value().source_id.clone(), e.value().book_url.clone()))
            .collect()
    }
}

#[derive(Clone)]
pub struct AudioPrefetchService {
    pub db: Database,
    pub runner: RuleRunner,
    pub audio_cache: AudioCacheService,
    pub enabled: bool,
    jobs: Arc<DashMap<String, tokio::task::AbortHandle>>,
    progress: Arc<DashMap<String, AudioPrefetchStatus>>,
}

impl AudioPrefetchService {
    pub fn new(db: Database, runner: RuleRunner, audio_cache: AudioCacheService, enabled: bool) -> Self {
        Self {
            db,
            runner,
            audio_cache,
            enabled,
            jobs: Arc::new(DashMap::new()),
            progress: Arc::new(DashMap::new()),
        }
    }

    pub async fn manifest(
        &self,
        source_id: &str,
        book_url: &str,
        chapter_url: &str,
        chapter_index: i32,
    ) -> Result<AudioChapterManifest, String> {
        let mut rows = self.db.list_audio_for_chapter(source_id, book_url, chapter_url).unwrap_or_default();
        if rows.is_empty() {
            let src = self.db.get_source(source_id).map_err(|e| e.to_string())?.ok_or("书源不存在")?;
            let bctx = BookContext::from_db(&self.db, source_id, book_url);
            let specs = self.runner.audio_tracks(&src.json, chapter_url, Some(bctx)).await.map_err(|e| e.0)?;
            let now = now_ms();
            let mut keep = Vec::with_capacity(specs.len());
            let mut recs = Vec::with_capacity(specs.len());
            for (i, sp) in specs.into_iter().enumerate() {
                let ck = url_hash(source_id, &sp.url);
                keep.push(ck.clone());
                recs.push(AudioCacheRecord {
                    cache_key: ck,
                    source_id: source_id.into(),
                    book_url: book_url.into(),
                    chapter_url: chapter_url.into(),
                    chapter_index,
                    segment_index: i as i32,
                    upstream_url: sp.url,
                    headers_json: sp.headers_json,
                    content_type: String::new(),
                    byte_size: 0,
                    duration_ms: 0,
                    state: "pending".into(),
                    last_error: None,
                    pinned: false,
                    listened: false,
                    created_at: now,
                    last_access_at: now,
                    file_path: String::new(),
                });
            }
            let _ = self.db.register_audio_tracks(&recs, &keep);
            rows = self.db.list_audio_for_chapter(source_id, book_url, chapter_url).unwrap_or_default();
        }
        let mut ready = 0i32;
        let mut tracks = Vec::with_capacity(rows.len());
        for (i, r) in rows.iter().enumerate() {
            let status = if r.state == "ready" && self.audio_cache.locate(r).is_some() {
                ready += 1;
                "ready".to_string()
            } else {
                r.state.clone()
            };
            tracks.push(AudioTrack {
                index: i as i32,
                key: r.cache_key.clone(),
                segment_index: r.segment_index,
                status,
                duration_ms: r.duration_ms,
                byte_size: r.byte_size,
            });
        }
        let total = tracks.len() as i32;
        let state = if total > 0 && ready >= total { "ready" } else if ready > 0 { "partial" } else { "pending" };
        Ok(AudioChapterManifest {
            source_id: source_id.into(),
            book_url: book_url.into(),
            chapter_url: chapter_url.into(),
            chapter_index,
            total,
            ready,
            state: state.into(),
            tracks,
        })
    }

    pub fn enqueue(&self, source_id: &str, book_url: &str, from_idx: i32, ahead: i32, pin: bool) -> i32 {
        if !self.enabled { return 0; }
        let span = ahead.clamp(0, MAX_AHEAD) + 1;
        let key = format!("{source_id}\n{book_url}");
        if pin {
            let _ = self.db.set_audio_book_pinned(source_id, book_url, true);
        }
        if let Some((_, old)) = self.jobs.remove(&key) { old.abort(); }
        self.progress.insert(key.clone(), AudioPrefetchStatus {
            source_id: source_id.into(),
            book_url: book_url.into(),
            running: true,
            done: 0,
            planned: span,
            current_chapter_index: from_idx,
            done_tracks: 0,
            planned_tracks: 0,
            failed: 0,
            last_error: None,
        });
        let this = self.clone();
        let sid = source_id.to_string();
        let burl = book_url.to_string();
        let k_clone = key.clone();
        let handle = tokio::spawn(async move {
            this.run_prefetch(&sid, &burl, from_idx, span, pin).await;
            this.progress.remove(&k_clone);
            this.jobs.remove(&k_clone);
        });
        self.jobs.insert(key, handle.abort_handle());
        span
    }

    async fn run_prefetch(&self, source_id: &str, book_url: &str, from_idx: i32, span: i32, pin: bool) {
        let key = format!("{source_id}\n{book_url}");
        let Ok(chs) = resolve_book_chapters(&self.db, &self.runner, source_id, book_url, None).await else { return; };
        let Ok(Some(src)) = self.db.get_source(source_id) else { return; };
        let hdrs = self.runner.media_headers(&src.json, &src.id);
        let start = from_idx.max(0) as usize;
        let targets: Vec<Chapter> = chs.into_iter().skip(start).take(span as usize).collect();
        if let Some(mut st) = self.progress.get_mut(&key) { st.planned = targets.len() as i32; }

        for ch in targets {
            if let Some(mut st) = self.progress.get_mut(&key) { st.current_chapter_index = ch.index; }
            let Ok(m) = self.manifest(source_id, book_url, &ch.url, ch.index).await else {
                if let Some(mut st) = self.progress.get_mut(&key) { st.failed += 1; }
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            };
            if pin { let _ = self.db.set_audio_book_pinned(source_id, book_url, true); }
            let rows = self.db.list_audio_for_chapter(source_id, book_url, &ch.url).unwrap_or_default();
            if let Some(mut st) = self.progress.get_mut(&key) {
                st.planned_tracks = rows.len() as i32;
                st.done_tracks = m.ready;
            }
            for batch in rows.chunks(2) {
                for rec in batch {
                    if rec.state == "ready" && self.audio_cache.locate(rec).is_some() { continue; }
                    let mut ok = false;
                    let mut err_msg = None;
                    for attempt in 0..2 {
                        match self.audio_cache.ensure_track(rec, &hdrs).await {
                            Ok(_) => { ok = true; break; }
                            Err(e) => {
                                err_msg = Some(e);
                                if attempt == 0 { tokio::time::sleep(Duration::from_secs(2)).await; }
                            }
                        }
                    }
                    if let Some(mut st) = self.progress.get_mut(&key) {
                        if ok { st.done_tracks += 1; } else { st.failed += 1; st.last_error = err_msg; }
                    }
                }
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            if let Some(mut st) = self.progress.get_mut(&key) { st.done += 1; }
            self.audio_cache.run_gc(false);
        }
    }

    pub fn cancel(&self, source_id: &str, book_url: &str) {
        let key = format!("{source_id}\n{book_url}");
        if let Some((_, h)) = self.jobs.remove(&key) { h.abort(); }
        self.progress.remove(&key);
    }

    pub fn active_statuses(&self) -> Vec<AudioPrefetchStatus> {
        self.progress.iter().map(|e| e.value().clone()).collect()
    }

    pub fn running_keys(&self) -> HashSet<(String, String)> {
        self.progress
            .iter()
            .map(|e| (e.value().source_id.clone(), e.value().book_url.clone()))
            .collect()
    }
}

pub fn purge_book_media_caches(
    manga_prefetch: &MangaPrefetchService,
    audio_prefetch: &AudioPrefetchService,
    image_cache: &ImageCacheService,
    audio_cache: &AudioCacheService,
    source_id: &str,
    book_url: &str,
) {
    manga_prefetch.cancel(source_id, book_url);
    audio_prefetch.cancel(source_id, book_url);
    image_cache.delete_book_comics(source_id, book_url);
    audio_cache.delete_book(source_id, book_url);
    image_cache.delete_book_illustrations(source_id, book_url);
}

// ==================== AutoCacheScheduler ====================

#[derive(Clone)]
pub struct AutoCacheScheduler {
    pub db: Database,
    pub book_cache: BookCacheService,
    pub manga_prefetch: MangaPrefetchService,
    pub audio_prefetch: AudioPrefetchService,
    last_run: Arc<DashMap<&'static str, i64>>,
    tick_lock: Arc<Mutex<()>>,
}

impl AutoCacheScheduler {
    pub fn new(
        db: Database,
        book_cache: BookCacheService,
        manga_prefetch: MangaPrefetchService,
        audio_prefetch: AudioPrefetchService,
    ) -> Self {
        Self {
            db,
            book_cache,
            manga_prefetch,
            audio_prefetch,
            last_run: Arc::new(DashMap::new()),
            tick_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn settings(&self) -> AutoCacheSettings {
        let get_bool = |k: &str| self.db.get_setting(k).ok().flatten().map(|s| s == "true").unwrap_or(false);
        let get_hours = |k: &str, legacy_k: &str| {
            self.db.get_setting(k).ok().flatten().and_then(|s| s.parse::<f64>().ok())
                .or_else(|| self.db.get_setting(legacy_k).ok().flatten().and_then(|s| s.parse::<f64>().ok()).map(|m| m / 60.0))
                .unwrap_or(1.0)
                .clamp(0.1, 240.0)
        };
        let get_i32 = |k: &str| self.db.get_setting(k).ok().flatten().and_then(|s| s.parse::<i32>().ok()).unwrap_or(1).max(1);
        AutoCacheSettings {
            novel_enabled: get_bool("auto_cache_novel_enabled"),
            novel_interval_hours: get_hours("auto_cache_novel_interval_hours", "auto_cache_novel_interval_minutes"),
            novel_books_per_round: get_i32("auto_cache_novel_books_per_round"),
            comic_enabled: get_bool("auto_cache_comic_enabled"),
            comic_interval_hours: get_hours("auto_cache_comic_interval_hours", "auto_cache_comic_interval_minutes"),
            comic_books_per_round: get_i32("auto_cache_comic_books_per_round"),
            comic_ignore_quota: get_bool("auto_cache_comic_ignore_quota"),
            audio_enabled: get_bool("auto_cache_audio_enabled"),
            audio_interval_hours: get_hours("auto_cache_audio_interval_hours", "auto_cache_audio_interval_minutes"),
            audio_books_per_round: get_i32("auto_cache_audio_books_per_round"),
            audio_ignore_quota: get_bool("auto_cache_audio_ignore_quota"),
        }
    }

    pub fn update_settings(&self, req: &AutoCacheSettingsUpdate) -> Result<AutoCacheSettings, String> {
        for h in [req.novel_interval_hours, req.comic_interval_hours, req.audio_interval_hours].into_iter().flatten() {
            if !(0.1..=240.0).contains(&h) || !h.is_finite() {
                return Err("自动缓存间隔必须在 0.1 ~ 240 小时之间".into());
            }
        }
        for n in [req.novel_books_per_round, req.comic_books_per_round, req.audio_books_per_round].into_iter().flatten() {
            if n < 1 {
                return Err("每轮缓存书籍数必须 >= 1".into());
            }
        }
        let set_b = |k: &str, v: Option<bool>| { if let Some(b) = v { let _ = self.db.set_setting(k, if b { "true" } else { "false" }); } };
        let set_f = |k: &str, v: Option<f64>| { if let Some(f) = v { let _ = self.db.set_setting(k, &f.to_string()); } };
        let set_i = |k: &str, v: Option<i32>| { if let Some(i) = v { let _ = self.db.set_setting(k, &i.to_string()); } };

        set_b("auto_cache_novel_enabled", req.novel_enabled);
        set_f("auto_cache_novel_interval_hours", req.novel_interval_hours);
        set_i("auto_cache_novel_books_per_round", req.novel_books_per_round);
        set_b("auto_cache_comic_enabled", req.comic_enabled);
        set_f("auto_cache_comic_interval_hours", req.comic_interval_hours);
        set_i("auto_cache_comic_books_per_round", req.comic_books_per_round);
        set_b("auto_cache_comic_ignore_quota", req.comic_ignore_quota);
        set_b("auto_cache_audio_enabled", req.audio_enabled);
        set_f("auto_cache_audio_interval_hours", req.audio_interval_hours);
        set_i("auto_cache_audio_books_per_round", req.audio_books_per_round);
        set_b("auto_cache_audio_ignore_quota", req.audio_ignore_quota);
        Ok(self.settings())
    }

    pub async fn tick(&self, force: bool) -> AutoCacheRunResult {
        let _guard = self.tick_lock.lock().await;
        let cfg = self.settings();
        let now = now_ms();
        let mut res = AutoCacheRunResult::default();

        if cfg.novel_enabled {
            let due = force || (now - self.last_run.get("novel").map(|v| *v).unwrap_or(0)) >= (cfg.novel_interval_hours * 3_600_000.0) as i64;
            if due {
                self.last_run.insert("novel", now);
                for cand in self.db.auto_cache_novel_candidates(cfg.novel_books_per_round as usize).unwrap_or_default() {
                    if self.book_cache.enqueue(cand) { res.novel_queued += 1; }
                }
            }
        }
        if cfg.comic_enabled {
            let due = force || (now - self.last_run.get("comic").map(|v| *v).unwrap_or(0)) >= (cfg.comic_interval_hours * 3_600_000.0) as i64;
            if due {
                self.last_run.insert("comic", now);
                let running = self.manga_prefetch.running_keys();
                let ready_counts = self.db.ready_manga_chapter_counts_by_book().unwrap_or_default();
                for book in self.db.list_bookshelf().unwrap_or_default() {
                    if res.comic_queued >= cfg.comic_books_per_round { break; }
                    if book.book_kind != "comic" || BookKind::is_local_ref(Some(&book.source_id), Some(&book.book_url)) { continue; }
                    let k = (book.source_id.clone(), book.book_url.clone());
                    if running.contains(&k) { continue; }
                    let toc_sz = read_cached_toc(&self.db, &book.source_id, &book.book_url).map(|c| c.len() as i32).unwrap_or(0);
                    if toc_sz > 0 && ready_counts.get(&k).copied().unwrap_or(0) >= toc_sz { continue; }
                    if self.manga_prefetch.enqueue(&book.source_id, &book.book_url, 0, MAX_AHEAD, cfg.comic_ignore_quota) > 0 {
                        res.comic_queued += 1;
                    }
                }
            }
        }
        if cfg.audio_enabled {
            let due = force || (now - self.last_run.get("audio").map(|v| *v).unwrap_or(0)) >= (cfg.audio_interval_hours * 3_600_000.0) as i64;
            if due {
                self.last_run.insert("audio", now);
                let running = self.audio_prefetch.running_keys();
                let ready_counts = self.db.ready_audio_chapter_counts_by_book().unwrap_or_default();
                for book in self.db.list_bookshelf().unwrap_or_default() {
                    if res.audio_queued >= cfg.audio_books_per_round { break; }
                    if book.book_kind != "audio" || BookKind::is_local_ref(Some(&book.source_id), Some(&book.book_url)) { continue; }
                    let k = (book.source_id.clone(), book.book_url.clone());
                    if running.contains(&k) { continue; }
                    let toc_sz = read_cached_toc(&self.db, &book.source_id, &book.book_url).map(|c| c.len() as i32).unwrap_or(0);
                    if toc_sz > 0 && ready_counts.get(&k).copied().unwrap_or(0) >= toc_sz { continue; }
                    if self.audio_prefetch.enqueue(&book.source_id, &book.book_url, 0, MAX_AHEAD, cfg.audio_ignore_quota) > 0 {
                        res.audio_queued += 1;
                    }
                }
            }
        }
        res
    }

    pub fn spawn_background(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            loop {
                interval.tick().await;
                let _ = this.tick(false).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(start: Option<i32>, end: Option<i32>, count: Option<i32>) -> CachedBookRequest {
        CachedBookRequest {
            source_id: "test".into(),
            book_url: "test://book".into(),
            toc_url: "test://toc".into(),
            start_index: start,
            end_index: end,
            count,
        }
    }

    #[test]
    fn effective_cache_span_defaults_to_five_chapters() {
        assert_eq!(effective_cache_span(&req(None, None, None)), (0, 5));
        assert_eq!(effective_cache_span(&req(Some(10), None, None)), (10, 15));
        assert_eq!(effective_cache_span(&req(None, None, Some(3))), (0, 3));
        assert_eq!(effective_cache_span(&req(None, Some(9), None)), (0, 10));
    }
}
