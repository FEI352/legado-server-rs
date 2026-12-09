use crate::atomic_store::{
    book_cache_hash, cover_cache_file_name, cover_cache_file_name_by_ext, move_cache_root,
    sha256_hex, sha256_str, AtomicFileStore, CACHE_LAYOUT_KEY, CACHE_LAYOUT_VERSION,
    CACHE_LAYOUT_VERSION_V2,
};
use crate::book_kind::LOC_BOOK_SOURCE_ID;
use crate::db::shelf::is_self_cover_reference;
use crate::db::{Database, COVER_MISSING_LIMIT};
use crate::models::{
    BookCoverCandidate, BookCoverRefreshRequest, BookCoverRefreshResult, BookshelfItem,
    CoverRefreshResponse,
};
use crate::network_security;
use crate::rule_runner::RuleRunner;
use crate::services::media_bytes::{
    decompress_gzip_if_needed, detect_image_content_type, looks_like_image, MAX_IMAGE_BYTES,
};
use dashmap::DashMap;
use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::Notify;

#[derive(Debug, Clone)]
pub struct CoverBookRef {
    pub source_id: String,
    pub book_url: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CachedCover {
    pub key: String,
    pub content_type: String,
    pub file_path: String,
}

#[derive(Clone)]
pub struct CoverCache {
    pub store: Arc<AtomicFileStore>,
    pub db: Database,
    pub client: reqwest::Client,
    written: Arc<DashMap<String, String>>,
    proxy_dir: PathBuf,
    quota_bytes: u64,
    proxy_in_flight: Arc<DashMap<String, Arc<Notify>>>,
}

impl CoverCache {
    pub fn new(root: PathBuf, db: Database) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("cover client");
        let proxy_dir = root.join("proxy");
        let _ = fs::create_dir_all(&proxy_dir);
        Self {
            store: Arc::new(AtomicFileStore::new(root)),
            db,
            client,
            written: Arc::new(DashMap::new()),
            proxy_dir,
            quota_bytes: 512 * 1024 * 1024,
            proxy_in_flight: Arc::new(DashMap::new()),
        }
    }

    pub fn with_quota_bytes(mut self, quota_bytes: u64) -> Self {
        self.quota_bytes = quota_bytes;
        self
    }

    pub fn file(&self, key: &str) -> Option<PathBuf> {
        let k = key.trim();
        if k.is_empty() {
            return None;
        }
        if let Some(rel) = self.written.get(k) {
            if let Some(p) = self.store.resolve_opt(rel.value()) {
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        if let Ok(Some(fp)) = self.db.cover_file_path(k) {
            if let Some(p) = self.store.resolve_opt(&fp) {
                if p.is_file() {
                    self.written.insert(k.to_string(), fp);
                    return Some(p);
                }
            }
        }
        if let Some(p) = self.store.find_flat_by_name_free(k) {
            if let Some(rel) = self.store.relative_of(&p) {
                let _ = self.db.update_cover_file_path(k, &rel);
                self.written.insert(k.to_string(), rel);
            }
            return Some(p);
        }
        // Check owner's bookHash
        if let Ok(owners) = self.db.cover_owners(k) {
            for owner in owners {
                let bh = book_cache_hash(&owner.source_id, &owner.book_url);
                if let Some(p) = self.store.find_flat_by_name_free(&bh) {
                    if let Some(rel) = self.store.relative_of(&p) {
                        let _ = self.db.update_cover_file_path(k, &rel);
                        self.written.insert(k.to_string(), rel);
                    }
                    return Some(p);
                }
            }
        }
        // Legacy fallback: covers/<key>
        if let Some(p) = self.store.resolve_opt(k) {
            if p.is_file() {
                return Some(p);
            }
        }
        None
    }

    pub fn save_bytes(
        &self,
        raw_bytes: &[u8],
        declared_ct: Option<&str>,
        book: Option<&CoverBookRef>,
        explicit_key: Option<&str>,
    ) -> Result<CachedCover, String> {
        let bytes = decompress_gzip_if_needed(raw_bytes, MAX_IMAGE_BYTES);
        if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
            return Err("封面图片为空或超出 5 MiB 上限".into());
        }
        let ct = detect_image_content_type(&bytes)
            .map(String::from)
            .or_else(|| declared_ct.map(|s| s.split(';').next().unwrap_or(s).trim().to_string()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "image/jpeg".to_string());
        let key = explicit_key
            .map(String::from)
            .unwrap_or_else(|| sha256_hex(&bytes));
        let (name_opt, hash_seg) = match book {
            Some(b) => (b.name.as_deref(), book_cache_hash(&b.source_id, &b.book_url)),
            None => (None, key.clone()),
        };
        let rel = cover_cache_file_name(name_opt, &hash_seg, Some(&ct));
        self.store.write(&rel, &bytes)?;
        let _ = self.db.record_cover_cache(&key, &ct, Some(&rel));
        self.written.insert(key.clone(), rel.clone());
        Ok(CachedCover {
            key,
            content_type: ct,
            file_path: rel,
        })
    }

    pub fn adopt(&self, key: &str, book: &CoverBookRef) {
        let Some(existing) = self.file(key) else { return; };
        let Some(fname) = existing.file_name().and_then(|s| s.to_str()) else { return; };
        let ext = fname.rsplit_once('.').map(|(_, e)| e).unwrap_or("jpg");
        let target_rel = cover_cache_file_name_by_ext(
            book.name.as_deref(),
            &book_cache_hash(&book.source_id, &book.book_url),
            ext,
        );
        if let Some(target_path) = self.store.resolve_opt(&target_rel) {
            if !target_path.exists() && fs::rename(&existing, &target_path).is_ok() {
                let _ = self.db.update_cover_file_path(key, &target_rel);
                self.written.insert(key.to_string(), target_rel);
            }
        }
    }

    pub fn delete(&self, key: &str) {
        if let Some(p) = self.file(key) {
            let _ = fs::remove_file(p);
        }
        self.written.remove(key);
    }

    pub async fn cache_url(
        &self,
        url: &str,
        book: Option<&CoverBookRef>,
        headers: &[(String, String)],
    ) -> Option<CachedCover> {
        let trimmed = url.trim();
        if trimmed.is_empty() || is_self_cover_reference(trimmed) {
            return None;
        }
        let key = sha256_str(trimmed);
        if let Some(existing) = self.file(&key) {
            if let Some(rel) = self.store.relative_of(&existing) {
                let ct = self
                    .db
                    .cover_content_type(&key)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "image/jpeg".into());
                return Some(CachedCover { key, content_type: ct, file_path: rel });
            }
        }

        let mut cur = network_security::resolve_and_validate_safe_http_target(trimmed, "封面").ok()?;
        for _ in 0..=4 {
            let mut hmap = HeaderMap::new();
            hmap.insert(reqwest::header::USER_AGENT, HeaderValue::from_static("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"));
            for (k, v) in headers {
                if k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("content-length") {
                    continue;
                }
                if let (Ok(hn), Ok(hv)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
                    hmap.insert(hn, hv);
                }
            }
            let resp = self.client.get(cur.clone()).headers(hmap).send().await.ok()?;
            if resp.status().is_redirection() {
                let loc = resp.headers().get(reqwest::header::LOCATION)?.to_str().ok()?;
                let next = cur.join(&crate::url_encoding::encode_illegal_url_chars(loc.trim())).ok()?;
                network_security::validate_safe_http_url(&next, "封面").ok()?;
                cur = next;
                continue;
            }
            if !resp.status().is_success() {
                return None;
            }
            let declared_ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(String::from);
            let mut buf = Vec::new();
            let mut stream = resp.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let c = chunk.ok()?;
                if buf.len() + c.len() > MAX_IMAGE_BYTES {
                    return None;
                }
                buf.extend_from_slice(&c);
            }
            let decompressed = decompress_gzip_if_needed(&buf, MAX_IMAGE_BYTES);
            if !looks_like_image(&decompressed) {
                return None;
            }
            return self
                .save_bytes(&decompressed, declared_ct.as_deref(), book, Some(&key))
                .ok();
        }
        None
    }

    pub async fn fetch_or_get_proxy(
        &self,
        url: &str,
        headers: &[(String, String)],
    ) -> Option<(Vec<u8>, String)> {
        let trimmed = url.trim();
        if trimmed.is_empty() || is_self_cover_reference(trimmed) {
            return None;
        }
        let key = sha256_str(trimmed);
        if let Some(hit) = self.read_proxy_file(&key) {
            return Some(hit);
        }

        let waiter = match self.proxy_in_flight.entry(key.clone()) {
            dashmap::mapref::entry::Entry::Occupied(occ) => Some(occ.get().clone()),
            dashmap::mapref::entry::Entry::Vacant(vac) => {
                vac.insert(Arc::new(Notify::new()));
                None
            }
        };
        if let Some(notify) = waiter {
            let _ = tokio::time::timeout(Duration::from_secs(20), notify.notified()).await;
            return self.read_proxy_file(&key);
        }

        struct ProxyGuard {
            map: Arc<DashMap<String, Arc<Notify>>>,
            key: String,
        }
        impl Drop for ProxyGuard {
            fn drop(&mut self) {
                if let Some((_, n)) = self.map.remove(&self.key) {
                    n.notify_waiters();
                }
            }
        }
        let _guard = ProxyGuard {
            map: self.proxy_in_flight.clone(),
            key: key.clone(),
        };

        let mut cur = network_security::resolve_and_validate_safe_http_target(trimmed, "封面").ok()?;
        for _ in 0..=4 {
            let mut hmap = HeaderMap::new();
            hmap.insert(
                reqwest::header::USER_AGENT,
                HeaderValue::from_static("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"),
            );
            let mut has_referer = false;
            for (k, v) in headers {
                if k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("content-length") {
                    continue;
                }
                if k.eq_ignore_ascii_case("referer") {
                    has_referer = true;
                }
                if let (Ok(hn), Ok(hv)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
                    hmap.insert(hn, hv);
                }
            }
            if !has_referer {
                if let Some(h) = cur.host_str() {
                    if let Ok(hv) = HeaderValue::from_str(&format!("{}://{h}/", cur.scheme())) {
                        hmap.insert(reqwest::header::REFERER, hv);
                    }
                }
            }
            let resp = self.client.get(cur.clone()).headers(hmap).send().await.ok()?;
            if resp.status().is_redirection() {
                let loc = resp.headers().get(reqwest::header::LOCATION)?.to_str().ok()?;
                let next = cur.join(&crate::url_encoding::encode_illegal_url_chars(loc.trim())).ok()?;
                network_security::validate_safe_http_url(&next, "封面").ok()?;
                cur = next;
                continue;
            }
            if !resp.status().is_success() {
                return None;
            }
            let declared_ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(String::from);
            let mut buf = Vec::new();
            let mut stream = resp.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let c = chunk.ok()?;
                if buf.len() + c.len() > MAX_IMAGE_BYTES {
                    return None;
                }
                buf.extend_from_slice(&c);
            }
            let bytes = decompress_gzip_if_needed(&buf, MAX_IMAGE_BYTES);
            if bytes.is_empty() || !looks_like_image(&bytes) {
                return None;
            }
            let ct = detect_image_content_type(&bytes)
                .map(String::from)
                .or_else(|| declared_ct.map(|s| s.split(';').next().unwrap_or(&s).trim().to_string()))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "image/jpeg".to_string());
            self.write_proxy_file(&key, &bytes, &ct);
            let _ = self.run_gc(false);
            return Some((bytes, ct));
        }
        None
    }

    fn read_proxy_file(&self, key: &str) -> Option<(Vec<u8>, String)> {
        let img_p = self.proxy_dir.join(format!("{key}.img"));
        let ct_p = self.proxy_dir.join(format!("{key}.ct"));
        let bytes = fs::read(&img_p).ok()?;
        let ct = fs::read_to_string(&ct_p)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| detect_image_content_type(&bytes).map(String::from))
            .unwrap_or_else(|| "image/jpeg".to_string());
        Some((bytes, ct))
    }

    fn write_proxy_file(&self, key: &str, bytes: &[u8], ct: &str) {
        let _ = fs::create_dir_all(&self.proxy_dir);
        let img_p = self.proxy_dir.join(format!("{key}.img"));
        let img_tmp = self.proxy_dir.join(format!("{key}.img.part"));
        let ct_p = self.proxy_dir.join(format!("{key}.ct"));
        let _ = fs::write(&ct_p, ct.as_bytes());
        if fs::write(&img_tmp, bytes).is_ok() {
            let _ = fs::rename(&img_tmp, &img_p);
        }
    }

    pub fn stats(&self) -> (u64, u64, usize) {
        let mut total_bytes = 0u64;
        let mut count = 0usize;
        if let Ok(rd) = fs::read_dir(&self.store.root) {
            for e in rd.flatten() {
                if let Ok(m) = e.metadata() {
                    if m.is_file() {
                        total_bytes += m.len();
                        count += 1;
                    }
                }
            }
        }
        if let Ok(rd) = fs::read_dir(&self.proxy_dir) {
            for e in rd.flatten() {
                if let Ok(m) = e.metadata() {
                    if m.is_file() {
                        total_bytes += m.len();
                        if e.path().extension().and_then(|s| s.to_str()) == Some("img") {
                            count += 1;
                        }
                    }
                }
            }
        }
        (total_bytes, self.quota_bytes, count)
    }

    pub fn clear_proxy_cache(&self) -> usize {
        let mut removed = 0usize;
        if let Ok(rd) = fs::read_dir(&self.proxy_dir) {
            for e in rd.flatten() {
                if fs::remove_file(e.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        removed
    }

    pub fn run_gc(&self, force: bool) -> usize {
        if self.quota_bytes == 0 {
            return 0;
        }
        let high = (self.quota_bytes as f64 * 0.95) as u64;
        let low = (self.quota_bytes as f64 * 0.85) as u64;
        let (mut total, _, _) = self.stats();
        if !force && total <= high {
            return 0;
        }
        let Ok(rd) = fs::read_dir(&self.proxy_dir) else {
            return 0;
        };
        let mut items = Vec::new();
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("img") {
                if let Ok(m) = e.metadata() {
                    items.push((p, m.len(), m.modified().unwrap_or(UNIX_EPOCH)));
                }
            }
        }
        items.sort_by_key(|x| x.2);
        let mut evicted = 0usize;
        for (p, len, _) in items {
            if total <= low {
                break;
            }
            let ct_p = p.with_extension("ct");
            let _ = fs::remove_file(&ct_p);
            if fs::remove_file(&p).is_ok() {
                total = total.saturating_sub(len);
                evicted += 1;
            }
        }
        evicted
    }
}

#[derive(Clone)]
pub struct CoverBackfillService {
    pub db: Database,
    pub cover_cache: CoverCache,
    pub runner: RuleRunner,
    self_heal_running: Arc<AtomicBool>,
}

impl CoverBackfillService {
    pub fn new(db: Database, cover_cache: CoverCache, runner: RuleRunner) -> Self {
        Self {
            db,
            cover_cache,
            runner,
            self_heal_running: Arc::new(AtomicBool::new(false)),
        }
    }

    pub async fn backfill_book(&self, book: &BookshelfItem, deep: bool) -> (bool, bool) {
        if book.source_id == LOC_BOOK_SOURCE_ID || book.book_url.starts_with("local://") {
            return (false, false);
        }
        let book_ref = CoverBookRef {
            source_id: book.source_id.clone(),
            book_url: book.book_url.clone(),
            name: Some(book.name.clone()),
        };

        // 1. Preferred URL
        if let Some(u) = book.cover_url.as_deref().filter(|s| !s.trim().is_empty() && !is_self_cover_reference(s)) {
            if let Some(c) = self.cover_cache.cache_url(u, Some(&book_ref), &[]).await {
                let _ = self.db.update_bookshelf_cover(&book.source_id, &book.book_url, &c.key, &c.content_type, Some(u), Some(&c.file_path));
                return (true, false);
            }
        }
        if !deep {
            return (false, false);
        }

        // 2. Own source details
        if let Ok(Some(src)) = self.db.get_source(&book.source_id) {
            let hdrs = self.runner.media_headers(&src.json, &src.id);
            if let Ok(det) = self.runner.details(&src.json, &book.book_url, None).await {
                if let Some(cu) = det.cover_url.as_deref().filter(|s| !s.trim().is_empty()) {
                    if let Some(c) = self.cover_cache.cache_url(cu, Some(&book_ref), &hdrs).await {
                        let _ = self.db.update_bookshelf_cover(&book.source_id, &book.book_url, &c.key, &c.content_type, Some(cu), Some(&c.file_path));
                        return (true, true);
                    }
                }
            }
        }

        // 3. Alternate sources (up to 4)
        for alt in book.alternate_sources.iter().take(4) {
            if let Some(cu) = alt.cover_url.as_deref().filter(|s| !s.trim().is_empty()) {
                if let Some(c) = self.cover_cache.cache_url(cu, Some(&book_ref), &[]).await {
                    let _ = self.db.update_bookshelf_cover(&book.source_id, &book.book_url, &c.key, &c.content_type, Some(cu), Some(&c.file_path));
                    return (true, true);
                }
            }
        }
        (false, false)
    }

    pub async fn refresh_bookshelf_covers(
        &self,
        source_id: Option<&str>,
        book_url: Option<&str>,
        deep: bool,
        limit: Option<usize>,
    ) -> CoverRefreshResponse {
        let shelf = self.db.list_bookshelf().unwrap_or_default();
        let targets: Vec<BookshelfItem> = shelf
            .into_iter()
            .filter(|b| b.source_id != LOC_BOOK_SOURCE_ID && !b.book_url.starts_with("local://"))
            .filter(|b| match (source_id, book_url) {
                (Some(sid), Some(burl)) => b.source_id == sid && b.book_url == burl,
                _ => b.cover_key.as_deref().map(|k| self.cover_cache.file(k).is_none()).unwrap_or(true),
            })
            .take(limit.unwrap_or(usize::MAX))
            .collect();

        let total = targets.len() as i32;
        let mut refreshed = 0i32;
        let mut failed = 0i32;
        let mut resourced = 0i32;
        for b in targets {
            let (ok, res) = self.backfill_book(&b, deep).await;
            if ok {
                refreshed += 1;
                if res { resourced += 1; }
            } else {
                failed += 1;
            }
        }
        CoverRefreshResponse {
            total,
            refreshed,
            failed,
            skipped: 0,
            resourced,
        }
    }

    pub async fn run_self_heal_round(&self, limit: usize) -> CoverRefreshResponse {
        if self.self_heal_running.swap(true, Ordering::SeqCst) {
            return CoverRefreshResponse::default();
        }
        let res = self.refresh_bookshelf_covers(None, None, true, Some(limit)).await;
        self.self_heal_running.store(false, Ordering::SeqCst);
        res
    }

    pub async fn refresh_bookmark_covers(&self, req: &BookCoverRefreshRequest) -> BookCoverRefreshResult {
        let mut res = BookCoverRefreshResult::default();
        let books = if req.books.is_empty() {
            self.db
                .list_bookmark_books()
                .unwrap_or_default()
                .into_iter()
                .filter(|b| b.cover_key.is_none())
                .map(|b| crate::models::BookmarkBookKey {
                    book_name: b.book_name,
                    book_author: b.book_author,
                })
                .collect()
        } else {
            req.books.clone()
        };

        let enabled_sources = self
            .db
            .list_search_source_records_for_scope(None, &[], None)
            .unwrap_or_default();

        for bk in books {
            if !req.force {
                if let Ok(Some(row)) = self.db.get_book_cover(&bk.book_name, bk.book_author.as_deref()) {
                    if row.cover_key.is_some() || row.missing_attempts >= COVER_MISSING_LIMIT {
                        res.skipped += 1;
                        continue;
                    }
                }
            }
            let mut found = false;
            for src in enabled_sources.iter().take(3) {
                if let Ok(items) = self.runner.search(&src.json, &bk.book_name).await {
                    if let Some(hit) = items.into_iter().find(|i| {
                        i.name.eq_ignore_ascii_case(&bk.book_name)
                            || i.name.trim_matches(|c| c == '《' || c == '》').eq_ignore_ascii_case(bk.book_name.trim_matches(|c| c == '《' || c == '》'))
                    }) {
                        if let Some(cu) = hit.cover_url.as_deref() {
                            let hdrs = self.runner.media_headers(&src.json, &src.id);
                            if let Some(cached) = self.cover_cache.cache_url(cu, None, &hdrs).await {
                                let _ = self.db.save_book_cover(&bk.book_name, bk.book_author.as_deref(), &cached.key);
                                let _ = self.db.attach_cover_to_shelf_rows(&bk.book_name, bk.book_author.as_deref(), &cached.key);
                                res.fetched += 1;
                                found = true;
                                break;
                            }
                        }
                    }
                }
            }
            if !found {
                let attempts = self.db.record_cover_miss(&bk.book_name, bk.book_author.as_deref()).unwrap_or(0);
                res.failed += 1;
                if attempts >= COVER_MISSING_LIMIT {
                    res.marked += 1;
                }
            }
        }
        res
    }

    pub async fn search_cover_candidates(
        &self,
        book_name: &str,
        book_author: Option<&str>,
        by_author_only: bool,
    ) -> Vec<BookCoverCandidate> {
        let keyword = if by_author_only {
            book_author.unwrap_or(book_name)
        } else {
            book_name
        };
        let sources = self
            .db
            .list_search_source_records_for_scope(None, &[], None)
            .unwrap_or_default();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for src in sources.iter().take(3) {
            if let Ok(items) = self.runner.search(&src.json, keyword).await {
                for item in items {
                    if let Some(cu) = item.cover_url.as_deref().filter(|s| !s.trim().is_empty()) {
                        if seen.insert(cu.to_string()) {
                            out.push(BookCoverCandidate {
                                source_id: item.source_id,
                                book_url: item.book_url,
                                name: item.name,
                                author: item.author,
                                cover_url: item.cover_url,
                            });
                            if out.len() >= 12 {
                                return out;
                            }
                        }
                    }
                }
            }
        }
        out
    }
}

pub fn migrate_cache_layout(
    db: &Database,
    comic_root: &Path,
    illustration_root: &Path,
    audio_root: &Path,
    cover_root: &Path,
) -> bool {
    let _ = fs::create_dir_all(illustration_root);
    let _ = fs::create_dir_all(comic_root);
    let _ = fs::create_dir_all(audio_root);
    let _ = fs::create_dir_all(cover_root);

    let current = db.get_setting(CACHE_LAYOUT_KEY).ok().flatten();
    if current.as_deref() == Some(CACHE_LAYOUT_VERSION) {
        return false;
    }
    if current.as_deref() == Some(CACHE_LAYOUT_VERSION_V2) {
        let moved = move_cache_root(illustration_root, comic_root);
        let _ = migrate_cover_filenames(db, cover_root);
        let _ = db.set_setting(CACHE_LAYOUT_KEY, CACHE_LAYOUT_VERSION);
        tracing::info!(
            "[cache] migrated v2 -> v3: moved {} comic files ({} bytes)",
            moved.files,
            moved.bytes
        );
        return true;
    }
    // v1 or fresh install
    let _ = AtomicFileStore::new(illustration_root.to_path_buf()).purge_all();
    let _ = AtomicFileStore::new(comic_root.to_path_buf()).purge_all();
    let _ = AtomicFileStore::new(audio_root.to_path_buf()).purge_all();
    let _ = db.delete_all_manga_image_rows();
    let _ = db.delete_all_audio_rows();
    let _ = migrate_cover_filenames(db, cover_root);
    let _ = db.set_setting(CACHE_LAYOUT_KEY, CACHE_LAYOUT_VERSION);
    true
}

fn migrate_cover_filenames(db: &Database, cover_root: &Path) -> usize {
    let store = AtomicFileStore::new(cover_root.to_path_buf());
    let mut renamed = 0usize;
    for row in db.list_cover_cache().unwrap_or_default() {
        let Some(legacy) = store.resolve_opt(&row.cache_key) else { continue; };
        if !legacy.is_file() { continue; }
        let Ok(owners) = db.cover_owners(&row.cache_key) else { continue; };
        let Some(owner) = owners.first() else { continue; };
        if let Ok(bytes) = fs::read(&legacy) {
            let ct = detect_image_content_type(&bytes).unwrap_or(&row.content_type);
            let rel = cover_cache_file_name(
                Some(&owner.name),
                &book_cache_hash(&owner.source_id, &owner.book_url),
                Some(ct),
            );
            if rel != row.cache_key {
                if let Some(target) = store.resolve_opt(&rel) {
                    if !target.exists() && fs::rename(&legacy, &target).is_ok() {
                        let _ = db.update_cover_file_path(&row.cache_key, &rel);
                        renamed += 1;
                    }
                }
            }
        }
    }
    renamed
}
