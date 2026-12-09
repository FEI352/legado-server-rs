use crate::atomic_store::sha256_str;
use dashmap::DashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;

const HIGH_WATER_RATIO: f64 = 0.95;
const LOW_WATER_RATIO: f64 = 0.85;
const MAX_RAM_ENTRIES: usize = 256;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Clone)]
struct RamPageEntry {
    source_id: String,
    epoch: u64,
    fetched_at_ms: i64,
    html: String,
}

#[derive(Clone)]
pub struct PageCacheService {
    disk_dir: Option<PathBuf>,
    quota_bytes: u64,
    default_ttl_secs: u64,
    ram: Arc<DashMap<String, RamPageEntry>>,
    in_flight: Arc<DashMap<String, Arc<Notify>>>,
    source_epochs: Arc<DashMap<String, u64>>,
    global_epoch: Arc<AtomicU64>,
}

impl PageCacheService {
    pub fn new(disk_dir: Option<PathBuf>, quota_bytes: u64, default_ttl_secs: u64) -> Self {
        if let Some(dir) = &disk_dir {
            let _ = fs::create_dir_all(dir);
        }
        Self {
            disk_dir,
            quota_bytes,
            default_ttl_secs,
            ram: Arc::new(DashMap::new()),
            in_flight: Arc::new(DashMap::new()),
            source_epochs: Arc::new(DashMap::new()),
            global_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn in_memory(default_ttl_secs: u64) -> Self {
        Self::new(None, 0, default_ttl_secs)
    }

    pub fn ttl_for_url(&self, url: &str) -> u64 {
        let lower = url.to_ascii_lowercase();
        if lower.contains("/so/")
            || lower.contains("search")
            || lower.contains("keyword=")
            || lower.contains("?q=")
            || lower.contains("&q=")
        {
            return self.default_ttl_secs.min(300);
        }
        self.default_ttl_secs
    }

    pub fn source_epoch(&self, source_id: &str) -> u64 {
        let g = self.global_epoch.load(Ordering::Relaxed);
        let s = self
            .source_epochs
            .get(source_id)
            .map(|v| *v.value())
            .unwrap_or(0);
        g.saturating_add(s)
    }

    pub fn make_key(source_id: &str, url: &str) -> String {
        sha256_str(&format!("{source_id}\n{}", url.trim()))
    }

    pub fn get(&self, source_id: &str, url: &str, max_age_secs: u64) -> Option<String> {
        if max_age_secs == 0 {
            return None;
        }
        let key = Self::make_key(source_id, url);
        let cur_epoch = self.source_epoch(source_id);
        let cutoff = now_ms() - (max_age_secs as i64 * 1000);

        if let Some(entry) = self.ram.get(&key) {
            if entry.epoch == cur_epoch && entry.fetched_at_ms >= cutoff {
                return Some(entry.html.clone());
            }
        }

        let dir = self.disk_dir.as_ref()?;
        let path = dir.join(format!("{key}.page"));
        let raw = fs::read_to_string(&path).ok()?;
        let (header, body) = raw.split_once('\n')?;
        let mut parts = header.split('\t');
        let epoch: u64 = parts.next()?.parse().ok()?;
        let fetched_at_ms: i64 = parts.next()?.parse().ok()?;
        let stored_sid = parts.next().unwrap_or("");
        if epoch != cur_epoch || fetched_at_ms < cutoff || (!source_id.is_empty() && stored_sid != source_id) {
            return None;
        }
        let html = body.to_string();
        self.insert_ram(&key, source_id, epoch, fetched_at_ms, &html);
        Some(html)
    }

    pub fn put(&self, source_id: &str, url: &str, html: &str) {
        if html.is_empty() {
            return;
        }
        let key = Self::make_key(source_id, url);
        let epoch = self.source_epoch(source_id);
        let ts = now_ms();
        self.insert_ram(&key, source_id, epoch, ts, html);

        if let Some(dir) = &self.disk_dir {
            if self.quota_bytes > 0 {
                let _ = fs::create_dir_all(dir);
                let path = dir.join(format!("{key}.page"));
                let tmp = dir.join(format!("{key}.page.part"));
                let clean_sid = source_id.replace(['\t', '\n', '\r'], " ");
                let payload = format!("{epoch}\t{ts}\t{clean_sid}\n{html}");
                if fs::write(&tmp, payload.as_bytes()).is_ok() {
                    let _ = fs::rename(&tmp, &path);
                }
                let _ = self.run_gc(false);
            }
        }
    }

    fn insert_ram(&self, key: &str, source_id: &str, epoch: u64, fetched_at_ms: i64, html: &str) {
        if html.len() > 2 * 1024 * 1024 {
            return;
        }
        if self.ram.len() >= MAX_RAM_ENTRIES {
            let keys: Vec<String> = self.ram.iter().take(64).map(|e| e.key().clone()).collect();
            for k in keys {
                self.ram.remove(&k);
            }
        }
        self.ram.insert(
            key.to_string(),
            RamPageEntry {
                source_id: source_id.to_string(),
                epoch,
                fetched_at_ms,
                html: html.to_string(),
            },
        );
    }

    pub fn invalidate_source(&self, source_id: &str) {
        let mut entry = self.source_epochs.entry(source_id.to_string()).or_insert(0);
        *entry.value_mut() = entry.value().saturating_add(1);
        drop(entry);
        let keys: Vec<String> = self
            .ram
            .iter()
            .filter(|e| e.value().source_id == source_id)
            .map(|e| e.key().clone())
            .collect();
        for k in keys {
            self.ram.remove(&k);
        }
    }

    pub fn clear_all(&self) -> usize {
        self.global_epoch.fetch_add(1, Ordering::Relaxed);
        self.ram.clear();
        let Some(dir) = &self.disk_dir else {
            return 0;
        };
        let mut removed = 0usize;
        if let Ok(rd) = fs::read_dir(dir) {
            for entry in rd.flatten() {
                if fs::remove_file(entry.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        removed
    }

    pub fn acquire_flight(&self, source_id: &str, url: &str) -> FlightSlot {
        let key = Self::make_key(source_id, url);
        if let Some(existing) = self.in_flight.get(&key) {
            return FlightSlot::Waiter(existing.value().clone());
        }
        let notify = Arc::new(Notify::new());
        match self.in_flight.entry(key.clone()) {
            dashmap::mapref::entry::Entry::Occupied(occ) => {
                FlightSlot::Waiter(occ.get().clone())
            }
            dashmap::mapref::entry::Entry::Vacant(vac) => {
                vac.insert(notify.clone());
                FlightSlot::Leader(FlightGuard {
                    map: self.in_flight.clone(),
                    key,
                    notify,
                })
            }
        }
    }

    pub fn stats(&self) -> (u64, u64, usize) {
        let Some(dir) = &self.disk_dir else {
            return (0, self.quota_bytes, 0);
        };
        let mut bytes = 0u64;
        let mut count = 0usize;
        if let Ok(rd) = fs::read_dir(dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|s| s.to_str()) == Some("page") {
                    if let Ok(meta) = entry.metadata() {
                        bytes += meta.len();
                        count += 1;
                    }
                }
            }
        }
        (bytes, self.quota_bytes, count)
    }

    pub fn run_gc(&self, force: bool) -> usize {
        let Some(dir) = &self.disk_dir else {
            return 0;
        };
        if self.quota_bytes == 0 {
            return 0;
        }
        let high = (self.quota_bytes as f64 * HIGH_WATER_RATIO) as u64;
        let low = (self.quota_bytes as f64 * LOW_WATER_RATIO) as u64;
        let Ok(rd) = fs::read_dir(dir) else {
            return 0;
        };
        let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
        let mut total = 0u64;
        for entry in rd.flatten() {
            let p = entry.path();
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    let len = meta.len();
                    total += len;
                    let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                    files.push((p, len, mtime));
                }
            }
        }
        if !force && total <= high {
            return 0;
        }
        files.sort_by_key(|f| f.2);
        let mut removed = 0usize;
        for (p, len, _) in files {
            if total <= low {
                break;
            }
            if fs::remove_file(&p).is_ok() {
                total = total.saturating_sub(len);
                removed += 1;
            }
        }
        removed
    }
}

pub enum FlightSlot {
    Leader(FlightGuard),
    Waiter(Arc<Notify>),
}

pub struct FlightGuard {
    map: Arc<DashMap<String, Arc<Notify>>>,
    key: String,
    notify: Arc<Notify>,
}

impl Drop for FlightGuard {
    fn drop(&mut self) {
        self.map.remove(&self.key);
        self.notify.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_cache_put_get_invalidate_and_gc() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = PageCacheService::new(Some(tmp.path().to_path_buf()), 300, 900);
        cache.put("https://ex.com", "https://ex.com/b/1", &"a".repeat(200));
        assert_eq!(cache.get("https://ex.com", "https://ex.com/b/1", 900).unwrap().len(), 200);
        std::thread::sleep(std::time::Duration::from_millis(15));
        cache.put("https://ex.com", "https://ex.com/b/2", &"b".repeat(200));
        // Disk GC should prune oldest entry when exceeding 300-byte high water
        let (bytes, quota, _cnt) = cache.stats();
        assert_eq!(quota, 300);
        assert!(bytes <= 300, "bytes={bytes} should be GC-bounded");

        cache.invalidate_source("https://ex.com");
        assert!(cache.get("https://ex.com", "https://ex.com/b/2", 900).is_none());
    }
}
