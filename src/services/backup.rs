use crate::book_kind::{BookKind, ShelfKind};
use crate::db::{now_ms, Database};
use crate::models::{
    BackupAutoExportResult, BackupBookmarkEntry, BackupExportResult, BackupExportSettings,
    BackupExportSettingsUpdate, BackupGroupEntry, BackupImportSummary, BackupShelfEntry, Chapter,
    HttpTts, ProgressMergeRequest, ProgressMergeResponse, ProgressSyncSettings, ReadingProgress,
};
use crate::services::cover_cache::CoverBackfillService;
use crate::services::webdav::WebDavService;
use crate::source_codec;
use chrono::Local;
use parking_lot::Mutex;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const MAX_ZIP_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ZIP_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
const DEFAULT_PROGRESS_DIR: &str = "legado/bookProgress";

pub fn sanitize_device_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|&c| (c as u32) >= 0x20 && !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .take(48)
        .collect();
    if cleaned.is_empty() { "web".into() } else { cleaned }
}

pub fn normalize_hhmm(raw: &str) -> Option<String> {
    let fixed = raw.trim().replace('：', ":");
    let (h_s, m_s) = fixed.split_once(':')?;
    let h: u32 = h_s.trim().parse().ok()?;
    let m: u32 = m_s.trim().parse().ok()?;
    if h <= 23 && m <= 59 {
        Some(format!("{h:02}:{m:02}"))
    } else {
        None
    }
}

pub fn sanitize_progress_dir(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Ok(DEFAULT_PROGRESS_DIR.to_string());
    }
    if trimmed.contains('\0') || trimmed.contains('\\') || trimmed.contains(':') {
        return Err("目录路径包含非法字符".into());
    }
    let segs: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() > 4 {
        return Err("目录层级不能超过 4 级".into());
    }
    for seg in &segs {
        if *seg == "." || *seg == ".." || seg.chars().count() > 64 || seg.chars().any(|c| c.is_control()) {
            return Err("目录段名无效".into());
        }
    }
    Ok(segs.join("/"))
}

// ==================== Backup Export / Import / Scheduler ====================

#[derive(Clone)]
pub struct BackupService {
    pub db: Database,
    pub webdav: WebDavService,
    pub cover_backfill: CoverBackfillService,
    last_scheduled_key: Arc<Mutex<String>>,
}

impl BackupService {
    pub fn new(db: Database, webdav: WebDavService, cover_backfill: CoverBackfillService) -> Self {
        Self {
            db,
            webdav,
            cover_backfill,
            last_scheduled_key: Arc::new(Mutex::new(String::new())),
        }
    }

    pub fn export_settings(&self) -> BackupExportSettings {
        let get = |k: &str, def: &str| self.db.get_setting(k).ok().flatten().unwrap_or_else(|| def.into());
        let get_b = |k: &str| self.db.get_setting(k).ok().flatten().map(|s| s == "true").unwrap_or(false);
        BackupExportSettings {
            export_dir: get("backup_export_dir", "legado"),
            device_name: get("backup_export_device", "web"),
            auto_export: get_b("backup_export_auto"),
            export_on_page_close: get_b("backup_export_on_page_close"),
            export_on_book_close: get_b("backup_export_on_book_close"),
            scheduled_export: get_b("backup_export_scheduled"),
            scheduled_time: get("backup_export_scheduled_time", "03:00"),
        }
    }

    pub fn update_export_settings(&self, req: &BackupExportSettingsUpdate) -> Result<BackupExportSettings, String> {
        if let Some(dir) = &req.export_dir {
            let clean = dir.trim().trim_matches('/');
            if clean.contains("..") || clean.contains('\\') || clean.contains('\0') {
                return Err("导出目录非法".into());
            }
            let _ = self.db.set_setting("backup_export_dir", clean);
        }
        if let Some(dev) = &req.device_name {
            let _ = self.db.set_setting("backup_export_device", &sanitize_device_name(dev));
        }
        if let Some(v) = req.auto_export {
            let _ = self.db.set_setting("backup_export_auto", if v { "true" } else { "false" });
        }
        if let Some(v) = req.export_on_page_close {
            let _ = self.db.set_setting("backup_export_on_page_close", if v { "true" } else { "false" });
        }
        if let Some(v) = req.export_on_book_close {
            let _ = self.db.set_setting("backup_export_on_book_close", if v { "true" } else { "false" });
        }
        if let Some(v) = req.scheduled_export {
            let _ = self.db.set_setting("backup_export_scheduled", if v { "true" } else { "false" });
        }
        if let Some(t) = &req.scheduled_time {
            let norm = normalize_hhmm(t).ok_or_else(|| "定时时间格式应为 HH:mm".to_string())?;
            let _ = self.db.set_setting("backup_export_scheduled_time", &norm);
        }
        Ok(self.export_settings())
    }

    pub fn export_zip_bytes(&self) -> Result<(Vec<u8>, BackupExportResult), String> {
        let cfg = self.export_settings();
        let groups = self.db.list_book_groups().map_err(|e| e.to_string())?;
        let bookmarks = self.db.list_all_bookmarks().map_err(|e| e.to_string())?;
        let shelf = self.db.list_bookshelf().map_err(|e| e.to_string())?;
        let sources_raw = self.db.export_sources(None).map_err(|e| e.to_string())?;
        let http_tts = self.db.list_http_tts(None).map_err(|e| e.to_string())?;
        let replace_rules = self.db.export_replace_rules(None).map_err(|e| e.to_string())?;
        let rss_raw = self.db.export_rss_sources().map_err(|e| e.to_string())?;

        // Build group ID mapping (1, 2, 4, ... or sequential powers / IDs)
        let mut group_id_map: HashMap<String, i64> = HashMap::new();
        let mut group_json_arr = Vec::new();
        for g in &groups {
            group_id_map.insert(g.name.to_lowercase(), g.id);
            group_json_arr.push(serde_json::json!({
                "bookSort": -1,
                "enableRefresh": true,
                "groupId": g.id,
                "groupName": g.name,
                "order": g.sort_order,
                "show": !g.is_private,
                "isPrivate": g.is_private,
            }));
        }

        let bookmark_json_arr: Vec<Value> = bookmarks
            .iter()
            .map(|b| {
                let mut m = Map::new();
                if let Some(a) = &b.book_author { m.insert("bookAuthor".into(), Value::String(a.clone())); }
                m.insert("bookName".into(), Value::String(b.book_name.clone()));
                if let Some(bt) = &b.book_text { m.insert("bookText".into(), Value::String(bt.clone())); }
                m.insert("chapterIndex".into(), Value::from(b.chapter_index));
                if let Some(cn) = &b.chapter_name { m.insert("chapterName".into(), Value::String(cn.clone())); }
                m.insert("chapterPos".into(), Value::from(b.chapter_pos));
                m.insert("content".into(), Value::String(b.content.clone().unwrap_or_default()));
                m.insert("time".into(), Value::from(b.created_at));
                Value::Object(m)
            })
            .collect();

        let bookshelf_json_arr: Vec<Value> = shelf
            .iter()
            .enumerate()
            .map(|(idx, b)| {
                let btype = match b.book_kind.as_str() {
                    "audio" => 32,
                    "comic" => 64,
                    "local" => 264,
                    _ => 8,
                };
                let dur_pos = if b.book_kind == "audio" {
                    b.position_ms.unwrap_or(0)
                } else {
                    0
                };
                let grp = b
                    .group_name
                    .as_deref()
                    .and_then(|gn| group_id_map.get(&gn.to_lowercase()).copied())
                    .unwrap_or(0);
                let mut m = Map::new();
                if let Some(a) = &b.author { m.insert("author".into(), Value::String(a.clone())); }
                m.insert("bookUrl".into(), Value::String(b.book_url.clone()));
                m.insert("canUpdate".into(), Value::Bool(true));
                if let Some(cu) = &b.cover_url { m.insert("coverUrl".into(), Value::String(cu.clone())); }
                m.insert("durChapterIndex".into(), Value::from(b.chapter_index.unwrap_or(0)));
                m.insert("durChapterPos".into(), Value::from(dur_pos));
                m.insert("durChapterTime".into(), Value::from(b.last_read_at));
                m.insert("group".into(), Value::from(grp));
                m.insert("kind".into(), Value::String(if b.completed { "已完结".into() } else { "连载中".into() }));
                m.insert("lastCheckCount".into(), Value::from(0));
                m.insert("lastCheckTime".into(), Value::from(0));
                m.insert("latestChapterTime".into(), Value::from(0));
                m.insert("name".into(), Value::String(b.name.clone()));
                m.insert("order".into(), Value::from(-((idx as i64) + 1)));
                m.insert("origin".into(), Value::String(b.source_id.clone()));
                if let Ok(Some(oname)) = self.db.get_source_name(&b.source_id) {
                    m.insert("originName".into(), Value::String(oname));
                }
                m.insert("originOrder".into(), Value::from(0));
                m.insert("syncTime".into(), Value::from(b.last_read_at));
                m.insert("tocUrl".into(), Value::String(b.toc_url.clone()));
                m.insert("totalChapterNum".into(), Value::from(b.total_chapters));
                m.insert("type".into(), Value::from(btype));
                if let Some(v) = &b.variable { m.insert("variable".into(), Value::String(v.clone())); }
                Value::Object(m)
            })
            .collect();

        let source_vals: Vec<Value> = sources_raw
            .iter()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .collect();
        let rss_vals: Vec<Value> = rss_raw
            .iter()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .collect();
        let http_tts_vals: Vec<Value> = http_tts
            .iter()
            .map(|t| {
                serde_json::json!({
                    "id": t.id,
                    "name": t.name,
                    "url": t.url,
                    "header": t.header.clone().unwrap_or_default(),
                    "contentType": t.content_type.clone().unwrap_or_default(),
                    "concurrentRate": t.concurrent_rate.clone().unwrap_or_default(),
                    "loginUrl": t.login_url.clone().unwrap_or_default(),
                    "loginCheckJs": t.login_check_js.clone().unwrap_or_default(),
                    "loginUi": t.login_ui.clone().unwrap_or_default(),
                    "jsLib": t.js_lib.clone().unwrap_or_default(),
                    "enabledCookieJar": t.enabled_cookie_jar,
                    "lastUpdateTime": t.last_update_time,
                })
            })
            .collect();
        let rule_vals: Vec<Value> = replace_rules
            .iter()
            .map(|r| {
                let id_val = r.id.parse::<i64>().map(Value::from).unwrap_or_else(|_| Value::String(r.id.clone()));
                serde_json::json!({
                    "id": id_val,
                    "name": r.name,
                    "group": r.group.clone().unwrap_or_default(),
                    "pattern": r.pattern,
                    "replacement": r.replacement,
                    "isRegex": r.is_regex,
                    "isEnabled": r.is_enabled,
                    "scope": r.scope.clone().unwrap_or_default(),
                    "excludeScope": r.exclude_scope.clone().unwrap_or_default(),
                    "scopeTitle": r.scope_title,
                    "scopeContent": r.scope_content,
                    "order": r.order,
                    "timeoutMillisecond": r.timeout_millisecond,
                })
            })
            .collect();

        // Exact 7 Legado backup files sorted case-insensitively
        let entries: [(&str, Value); 7] = [
            ("bookGroup.json", Value::Array(group_json_arr)),
            ("bookmark.json", Value::Array(bookmark_json_arr)),
            ("bookshelf.json", Value::Array(bookshelf_json_arr)),
            ("bookSource.json", Value::Array(source_vals)),
            ("httpTTS.json", Value::Array(http_tts_vals)),
            ("replaceRule.json", Value::Array(rule_vals)),
            ("rssSources.json", Value::Array(rss_vals)),
        ];

        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for (fname, val) in &entries {
                zip.start_file(*fname, opts).map_err(|e| e.to_string())?;
                let text = serde_json::to_string_pretty(val).map_err(|e| e.to_string())?;
                zip.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
            }
            zip.finish().map_err(|e| e.to_string())?;
        }
        let zip_bytes = cursor.into_inner();
        let date = Local::now().format("%Y-%m-%d").to_string();
        let dev = sanitize_device_name(&cfg.device_name);
        let file_name = if dev.is_empty() {
            format!("backup{date}.zip")
        } else {
            format!("backup{date}-{dev}.zip")
        };
        let rel_path = if cfg.export_dir.trim().is_empty() {
            file_name.clone()
        } else {
            format!("{}/{file_name}", cfg.export_dir.trim().trim_matches('/'))
        };
        let meta = BackupExportResult {
            file_name,
            path: rel_path,
            size: zip_bytes.len() as i64,
            books: shelf.len() as i32,
            sources: sources_raw.len() as i32,
            bookmarks: bookmarks.len() as i32,
            groups: groups.len() as i32,
        };
        Ok((zip_bytes, meta))
    }

    pub fn export_to_webdav(&self) -> Result<BackupExportResult, String> {
        let (bytes, meta) = self.export_zip_bytes()?;
        let target = self.webdav.resolve(&meta.path)?;
        if let Some(p) = target.parent() {
            fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let tmp = target.with_extension("zip.part");
        fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &target).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            e.to_string()
        })?;
        Ok(meta)
    }

    pub fn export_auto(&self, trigger: &str) -> BackupAutoExportResult {
        let cfg = self.export_settings();
        if !cfg.auto_export {
            return BackupAutoExportResult { exported: false, reason: Some("auto_export_disabled".into()), ..Default::default() };
        }
        let enabled = match trigger {
            "page" => cfg.export_on_page_close,
            "book" => cfg.export_on_book_close,
            "scheduled" => cfg.scheduled_export,
            _ => false,
        };
        if !enabled {
            return BackupAutoExportResult { exported: false, reason: Some("trigger_disabled".into()), ..Default::default() };
        }
        match self.export_to_webdav() {
            Ok(m) => BackupAutoExportResult {
                exported: true,
                reason: None,
                file_name: Some(m.file_name),
                path: Some(m.path),
                size: m.size,
            },
            Err(e) => BackupAutoExportResult {
                exported: false,
                reason: Some(e),
                ..Default::default()
            },
        }
    }

    pub fn spawn_scheduler(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(20));
            loop {
                interval.tick().await;
                let cfg = this.export_settings();
                if !cfg.auto_export || !cfg.scheduled_export { continue; }
                let now = Local::now();
                let cur_hm = now.format("%H:%M").to_string();
                if cur_hm == cfg.scheduled_time {
                    let run_key = format!("{} {}", now.format("%Y-%m-%d"), cfg.scheduled_time);
                    let should = {
                        let mut guard = this.last_scheduled_key.lock();
                        if *guard != run_key {
                            *guard = run_key;
                            true
                        } else {
                            false
                        }
                    };
                    if should {
                        let res = this.export_auto("scheduled");
                        tracing::info!("[backup-scheduler] scheduled export result: {:?}", res);
                    }
                }
            }
        });
    }

    pub fn import_zip_bytes(&self, bytes: &[u8]) -> Result<BackupImportSummary, String> {
        let mut archive = ZipArchive::new(Cursor::new(bytes))
            .map_err(|e| format!("无效的备份 ZIP 文件: {e}"))?;
        let mut files: HashMap<String, String> = HashMap::new();
        let mut total_uncompressed = 0u64;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
            if entry.is_dir() { continue; }
            let base = entry.name().rsplit('/').next().unwrap_or(entry.name()).to_ascii_lowercase();
            let mut buf = Vec::new();
            let mut lim = (&mut entry).take(MAX_ZIP_ENTRY_BYTES + 1);
            lim.read_to_end(&mut buf).map_err(|e| e.to_string())?;
            if buf.len() as u64 > MAX_ZIP_ENTRY_BYTES {
                return Err(format!("备份条目过大: {base}"));
            }
            total_uncompressed += buf.len() as u64;
            if total_uncompressed > MAX_ZIP_TOTAL_BYTES {
                return Err("备份包解压体积超出 256 MiB 上限".into());
            }
            let text = String::from_utf8_lossy(&buf)
                .trim_start_matches('\u{feff}')
                .to_string();
            files.insert(base, text);
        }

        let mut summary = BackupImportSummary::default();
        let mut had_primary = false;

        // 1. bookSource.json (apply_groups = true)
        if let Some(raw) = files.get("booksource.json") {
            if let Ok(items) = source_codec::parse_source_list(raw) {
                if !items.is_empty() {
                    had_primary = true;
                    let r = self.db.import_sources(&items, true, true).map_err(|e| e.to_string())?;
                    summary.sources = r.imported;
                    summary.sources_updated = r.updated;
                    summary.source_groups = r.source_groups;
                }
            }
        }

        // 2. replaceRule.json
        if let Some(raw) = files.get("replacerule.json") {
            if let Ok(rules) = source_codec::parse_replace_rules_json(raw) {
                if !rules.is_empty() {
                    had_primary = true;
                    let r = self.db.import_replace_rules(&rules).map_err(|e| e.to_string())?;
                    summary.rules = r.imported;
                    summary.rules_updated = r.updated;
                }
            }
        }

        // 3. httpTTS.json
        if let Some(raw) = files.get("httptts.json") {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw) {
                let mut list = Vec::new();
                for v in arr {
                    if let Ok(mut t) = serde_json::from_value::<HttpTts>(v) {
                        if !t.url.trim().is_empty() {
                            if t.header.as_deref().map(|s| s.trim().is_empty()).unwrap_or(false) { t.header = None; }
                            if t.content_type.as_deref().map(|s| s.trim().is_empty()).unwrap_or(false) { t.content_type = None; }
                            list.push(t);
                        }
                    }
                }
                if !list.is_empty() {
                    let _ = self.db.import_http_tts(&list);
                }
            }
        }

        // 4. rssSources.json
        if let Some(raw) = files.get("rsssources.json") {
            if let Ok(items) = source_codec::parse_source_list(raw) {
                if !items.is_empty() {
                    let _ = self.db.import_rss_sources(&items);
                }
            }
        }

        // Parse bookGroup.json for resolving group IDs
        let mut backup_groups: Vec<BackupGroupEntry> = Vec::new();
        let mut group_id_to_name: HashMap<i64, String> = HashMap::new();
        if let Some(raw) = files.get("bookgroup.json") {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw) {
                for v in arr {
                    let gid = v.get("groupId").and_then(Value::as_i64).unwrap_or(0);
                    let gname = v.get("groupName").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    if gid <= 0 || gname.is_empty() { continue; }
                    let order = v.get("order").and_then(Value::as_i64).unwrap_or(0) as i32;
                    let is_private = v.get("isPrivate").and_then(Value::as_bool)
                        .unwrap_or_else(|| v.get("show").and_then(Value::as_bool).map(|s| !s).unwrap_or(false));
                    group_id_to_name.insert(gid, gname.clone());
                    backup_groups.push(BackupGroupEntry {
                        group_id: gid,
                        group_name: gname,
                        order,
                        built_in: false,
                        is_private,
                    });
                }
            }
        }

        // 5. bookshelf.json
        let mut imported_shelf: Vec<BackupShelfEntry> = Vec::new();
        let mut used_group_names: HashSet<String> = HashSet::new();
        if let Some(raw) = files.get("bookshelf.json") {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw) {
                if !arr.is_empty() { had_primary = true; }
                for v in arr {
                    let book_url = v.get("bookUrl").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    let origin = v.get("origin").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    let name = v.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    let btype = v.get("type").map(|t| t.to_string());
                    if book_url.is_empty() || name.is_empty() { continue; }

                    let sk = ShelfKind::of(Some(&book_url), Some(&origin), btype.as_deref());
                    if sk == ShelfKind::Local {
                        summary.skipped_local += 1;
                        continue;
                    }
                    let explicit_kind = match btype.as_deref().map(str::trim) {
                        Some("32") => Some("audio"),
                        Some("64") => Some("comic"),
                        _ => match sk {
                            ShelfKind::Audio => Some("audio"),
                            ShelfKind::Comic => Some("comic"),
                            _ => None,
                        },
                    };
                    let book_kind = BookKind::resolve_or_none(explicit_kind, Some(&book_url), None);
                    let group_mask = v.get("group").and_then(Value::as_i64).unwrap_or(0);
                    let group_name = group_id_to_name
                        .get(&group_mask)
                        .cloned()
                        .or_else(|| {
                            // Bitmask fallback in Android Legado
                            backup_groups
                                .iter()
                                .find(|g| g.group_id > 0 && (group_mask & g.group_id) == g.group_id)
                                .map(|g| g.group_name.clone())
                        });
                    if let Some(gn) = &group_name {
                        used_group_names.insert(gn.to_lowercase());
                    }
                    let toc_url = v
                        .get("tocUrl")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&book_url)
                        .to_string();
                    let read_at = v
                        .get("durChapterTime")
                        .and_then(Value::as_i64)
                        .or_else(|| v.get("syncTime").and_then(Value::as_i64))
                        .unwrap_or(0);
                    let kind_str = v.get("kind").and_then(Value::as_str).unwrap_or("");
                    let completed = kind_str.contains("完结");
                    imported_shelf.push(BackupShelfEntry {
                        source_id: origin,
                        book_url,
                        name,
                        author: v.get("author").and_then(Value::as_str).map(String::from),
                        toc_url,
                        cover_url: v.get("coverUrl").and_then(Value::as_str).map(String::from),
                        completed,
                        chapter_index: v.get("durChapterIndex").and_then(Value::as_i64).unwrap_or(0) as i32,
                        read_at,
                        chapter_pos: v.get("durChapterPos").and_then(Value::as_i64).unwrap_or(0) as i32,
                        kind: sk,
                        group_name,
                        book_kind,
                        variable: v.get("variable").and_then(Value::as_str).map(String::from),
                    });
                }
            }
        }

        if !imported_shelf.is_empty() {
            let r = self.db.import_library(&imported_shelf).map_err(|e| e.to_string())?;
            summary.books = r.imported;
            summary.books_updated = r.updated;
            summary.progress = r.progress;
            let active_groups: Vec<BackupGroupEntry> = backup_groups
                .into_iter()
                .filter(|g| used_group_names.contains(&g.group_name.to_lowercase()))
                .collect();
            let _ = self.db.import_book_groups(&active_groups, &imported_shelf);
            let _ = self.db.backfill_book_kind_from_sources();
            summary.covers_queued = imported_shelf.len() as i32;
            let bf = self.cover_backfill.clone();
            tokio::spawn(async move {
                let _ = bf.refresh_bookshelf_covers(None, None, false, None).await;
            });
        }

        // 7. bookmark.json (imported unconditionally)
        if let Some(raw) = files.get("bookmark.json") {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw) {
                let entries: Vec<BackupBookmarkEntry> = arr
                    .into_iter()
                    .filter_map(|v| {
                        let book_name = v.get("bookName").and_then(Value::as_str)?.trim().to_string();
                        if book_name.is_empty() { return None; }
                        Some(BackupBookmarkEntry {
                            book_name,
                            book_author: v.get("bookAuthor").and_then(Value::as_str).map(String::from),
                            chapter_index: v.get("chapterIndex").and_then(Value::as_i64).unwrap_or(0) as i32,
                            chapter_name: v.get("chapterName").and_then(Value::as_str).map(String::from),
                            chapter_pos: v.get("chapterPos").and_then(Value::as_i64).unwrap_or(0) as i32,
                            book_text: v.get("bookText").and_then(Value::as_str).map(String::from),
                            content: v.get("content").and_then(Value::as_str).map(String::from),
                            time: v.get("time").and_then(Value::as_i64).unwrap_or(0),
                        })
                    })
                    .collect();
                if !entries.is_empty() {
                    summary.bookmarks = self.db.import_bookmarks(&entries).unwrap_or(0);
                }
            }
        }

        if !had_primary && summary.bookmarks == 0 {
            return Err("备份包中未包含有效的书源、替换规则或书架数据".into());
        }
        Ok(summary)
    }
}

// ==================== BookProgressSync ====================

#[derive(Clone)]
pub struct BookProgressSync {
    pub db: Database,
    pub webdav: WebDavService,
}

#[derive(Debug, Clone)]
struct FileProgress {
    name: String,
    author: String,
    chapter_index: i32,
    chapter_pos: i32,
    chapter_time: i64,
    chapter_title: String,
    path: PathBuf,
}

impl BookProgressSync {
    pub fn new(db: Database, webdav: WebDavService) -> Self {
        Self { db, webdav }
    }

    pub fn directory_name(&self) -> String {
        self.db
            .get_setting("progress_sync_directory")
            .ok()
            .flatten()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_PROGRESS_DIR.to_string())
    }

    pub fn settings(&self) -> ProgressSyncSettings {
        let dir_name = self.directory_name();
        let resolved = self.webdav.resolve(&dir_name).ok();
        let (available, count) = match &resolved {
            Some(p) if p.is_dir() => {
                let n = fs::read_dir(p)
                    .map(|rd| {
                        rd.flatten()
                            .filter(|e| e.path().extension().and_then(|s| s.to_str()).map(|x| x.eq_ignore_ascii_case("json")).unwrap_or(false))
                            .count() as i32
                    })
                    .unwrap_or(0);
                (true, n)
            }
            _ => (false, 0),
        };
        ProgressSyncSettings {
            directory_name: dir_name,
            directory_path: resolved.map(|p| p.display().to_string()),
            available,
            file_count: count,
        }
    }

    pub fn update_directory(&self, raw: &str) -> Result<ProgressSyncSettings, String> {
        let clean = sanitize_progress_dir(raw)?;
        let _ = self.db.set_setting("progress_sync_directory", &clean);
        if let Ok(p) = self.webdav.resolve(&clean) {
            let _ = fs::create_dir_all(p);
        }
        Ok(self.settings())
    }

    fn kind_suffix(kind: Option<&str>) -> &'static str {
        match kind.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("audio") => "_audio",
            Some("comic") => "_comic",
            _ => "",
        }
    }

    fn sanitize_fname(s: &str) -> String {
        s.chars()
            .filter(|&c| !matches!(c, '\r' | '\n' | '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>'))
            .collect::<String>()
            .trim()
            .to_string()
    }

    fn find_progress_file(&self, dir: &Path, book_name: &str, author: Option<&str>, kind: Option<&str>) -> Option<FileProgress> {
        if !dir.is_dir() { return None; }
        let suffix = Self::kind_suffix(kind);
        let safe_name = Self::sanitize_fname(book_name);
        let safe_author = author.map(Self::sanitize_fname).filter(|s| !s.is_empty());

        let mut candidates = Vec::new();
        if let Some(a) = &safe_author {
            candidates.push(format!("{safe_name}_{a}{suffix}.json"));
            if !suffix.is_empty() {
                candidates.push(format!("{safe_name}{suffix}_{a}.json"));
            }
        }
        candidates.push(format!("{safe_name}{suffix}.json"));

        for c in candidates {
            let p = dir.join(&c);
            if p.is_file() {
                if let Some(fp) = read_progress_json(&p) {
                    return Some(fp);
                }
            }
        }

        // Normalized fallback scan respecting strict kind suffix isolation
        let target_norm = normalize_for_match(book_name);
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if !p.is_file() { continue; }
                let fname = e.file_name().to_string_lossy().to_string();
                let Some(stem) = fname.strip_suffix(".json") else { continue; };
                let has_audio = stem.ends_with("_audio") || stem.contains("_audio_");
                let has_comic = stem.ends_with("_comic") || stem.contains("_comic_");
                match suffix {
                    "_audio" if !has_audio => continue,
                    "_comic" if !has_comic => continue,
                    "" if (has_audio || has_comic) => continue,
                    _ => {}
                }
                let bare = stem.strip_suffix(suffix).unwrap_or(stem);
                let first_part = bare.rsplit_once('_').map(|(a, _)| a).unwrap_or(bare);
                if normalize_for_match(first_part) == target_norm || normalize_for_match(bare) == target_norm {
                    if let Some(fp) = read_progress_json(&p) {
                        return Some(fp);
                    }
                }
            }
        }
        None
    }

    pub fn sync_progress_to_file(&self, p: &ReadingProgress) {
        let Ok(dir) = self.webdav.resolve(&self.directory_name()) else { return; };
        let _ = fs::create_dir_all(&dir);
        let shelf = self.db.get_shelf_book(&p.source_id, &p.book_url).ok().flatten();
        let Some(book) = shelf else { return; };
        let kind = p.book_kind.as_deref().or(Some(book.book_kind.as_str()));
        let existing = self.find_progress_file(&dir, &book.name, book.author.as_deref(), kind);

        let (file_path, out_name, out_author, prev_pos) = match existing {
            Some(ex) => (ex.path, ex.name, ex.author, ex.chapter_pos),
            None => {
                let suffix = Self::kind_suffix(kind);
                let sn = Self::sanitize_fname(&book.name);
                let fname = match book.author.as_deref().map(Self::sanitize_fname).filter(|s| !s.is_empty()) {
                    Some(sa) => format!("{sn}_{sa}{suffix}.json"),
                    None => format!("{sn}{suffix}.json"),
                };
                (dir.join(fname), book.name.clone(), book.author.clone().unwrap_or_default(), 0)
            }
        };

        let chapter_pos = match p.position_ms {
            Some(ms) => ms as i32,
            None => prev_pos,
        };
        let title = p.chapter_title.clone().unwrap_or_default();
        let ts = if p.updated_at > 0 { p.updated_at } else { now_ms() };

        // Fixed key order matching Legado Android
        let json = format!(
            "{{\n  \"author\": {},\n  \"durChapterIndex\": {},\n  \"durChapterPos\": {},\n  \"durChapterTime\": {},\n  \"durChapterTitle\": {},\n  \"name\": {}\n}}",
            serde_json::to_string(&out_author).unwrap(),
            p.chapter_index,
            chapter_pos,
            ts,
            serde_json::to_string(&title).unwrap(),
            serde_json::to_string(&out_name).unwrap(),
        );
        let tmp = file_path.with_extension("json.tmp");
        if fs::write(&tmp, json.as_bytes()).is_ok() {
            let _ = fs::rename(&tmp, &file_path);
        }
    }

    pub fn merge(&self, req: &ProgressMergeRequest) -> ProgressMergeResponse {
        let db_prog = self.db.get_progress(&req.source_id, &req.book_url).ok().flatten();
        let shelf = self.db.get_shelf_book(&req.source_id, &req.book_url).ok().flatten();
        let Some(book) = shelf else {
            return ProgressMergeResponse {
                source: "db".into(),
                progress: db_prog,
                file_found: false,
                aligned_index: None,
            };
        };
        let kind = req.book_kind.as_deref().or(Some(book.book_kind.as_str()));
        let Ok(dir) = self.webdav.resolve(&self.directory_name()) else {
            return ProgressMergeResponse { source: "db".into(), progress: db_prog, file_found: false, aligned_index: None };
        };
        let Some(fp) = self.find_progress_file(&dir, &book.name, book.author.as_deref(), kind) else {
            return ProgressMergeResponse { source: "db".into(), progress: db_prog, file_found: false, aligned_index: None };
        };

        let aligned = if req.chapters.is_empty() {
            fp.chapter_index
        } else {
            align_chapter(fp.chapter_index, &fp.chapter_title, &req.chapters)
        };

        let file_wins = match &db_prog {
            None => true,
            Some(dbp) => {
                if aligned > dbp.chapter_index {
                    true
                } else if aligned < dbp.chapter_index {
                    false
                } else {
                    fp.chapter_pos > 0 && dbp.scroll_position == 0.0
                }
            }
        };

        if !file_wins {
            return ProgressMergeResponse {
                source: "db".into(),
                progress: db_prog,
                file_found: true,
                aligned_index: Some(aligned),
            };
        }

        let ch_url = req
            .chapters
            .get(aligned.max(0) as usize)
            .map(|c| c.url.clone())
            .or_else(|| db_prog.as_ref().map(|p| p.chapter_url.clone()))
            .unwrap_or_default();
        let pos_ms = if kind == Some("audio") && fp.chapter_pos > 0 {
            Some(fp.chapter_pos as i64)
        } else {
            db_prog.as_ref().and_then(|p| p.position_ms)
        };
        let merged = ReadingProgress {
            source_id: req.source_id.clone(),
            book_url: req.book_url.clone(),
            chapter_url: ch_url,
            chapter_index: aligned,
            scroll_position: 0.0,
            updated_at: fp.chapter_time.max(now_ms()),
            chapter_title: if fp.chapter_title.is_empty() { None } else { Some(fp.chapter_title) },
            position_ms: pos_ms,
            book_kind: kind.map(String::from),
        };
        let saved = self.db.save_progress(&merged).unwrap_or(merged);
        ProgressMergeResponse {
            source: "file".into(),
            progress: Some(saved),
            file_found: true,
            aligned_index: Some(aligned),
        }
    }
}

fn read_progress_json(path: &Path) -> Option<FileProgress> {
    let raw = fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
    Some(FileProgress {
        name: v.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
        author: v.get("author").and_then(Value::as_str).unwrap_or("").to_string(),
        chapter_index: v.get("durChapterIndex").and_then(Value::as_i64).unwrap_or(0) as i32,
        chapter_pos: v.get("durChapterPos").and_then(Value::as_i64).unwrap_or(0) as i32,
        chapter_time: v.get("durChapterTime").and_then(Value::as_i64).unwrap_or(0),
        chapter_title: v.get("durChapterTitle").and_then(Value::as_str).unwrap_or("").to_string(),
        path: path.to_path_buf(),
    })
}

pub fn normalize_for_match(raw: &str) -> String {
    raw.chars()
        .filter_map(|c| {
            let mapped = if c == '\u{3000}' {
                ' '
            } else if ('\u{FF01}'..='\u{FF5E}').contains(&c) {
                char::from_u32(c as u32 - 0xFEE0).unwrap_or(c)
            } else {
                c
            };
            if mapped.is_whitespace() || mapped.is_ascii_punctuation() || "，。！？、；：（）【】《》“”‘’—…·".contains(mapped) {
                None
            } else {
                Some(mapped.to_lowercase().to_string())
            }
        })
        .collect()
}

fn titles_similar(a: &str, b: &str) -> bool {
    let na = normalize_for_match(a);
    let nb = normalize_for_match(b);
    if na.is_empty() || nb.is_empty() { return false; }
    if na == nb { return true; }
    if na.contains(&nb) || nb.contains(&na) {
        let short = na.chars().count().min(nb.chars().count()) as f64;
        let long = na.chars().count().max(nb.chars().count()) as f64;
        return (short / long) >= 0.6;
    }
    false
}

pub fn align_chapter(file_index: i32, target_title: &str, chapters: &[Chapter]) -> i32 {
    if chapters.is_empty() { return file_index.max(0); }
    let idx = file_index as usize;
    if idx < chapters.len() && titles_similar(&chapters[idx].title, target_title) {
        return file_index;
    }
    let norm_t = normalize_for_match(target_title);
    if !norm_t.is_empty() {
        if let Some((i, _)) = chapters.iter().enumerate().find(|(_, c)| normalize_for_match(&c.title) == norm_t) {
            return i as i32;
        }
        if let Some((i, _)) = chapters.iter().enumerate().find(|(_, c)| {
            let nc = normalize_for_match(&c.title);
            !nc.is_empty() && (nc.contains(&norm_t) || norm_t.contains(&nc))
        }) {
            return i as i32;
        }
    }
    file_index.clamp(0, (chapters.len() - 1) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_chapter_across_offset_and_fullwidth_punctuation() {
        let chs = vec![
            Chapter { index: 0, title: "序章".into(), url: "u0".into() },
            Chapter { index: 1, title: "第一章：风暴前夕".into(), url: "u1".into() },
            Chapter { index: 2, title: "第二章 归来".into(), url: "u2".into() },
        ];
        assert_eq!(align_chapter(0, "第一章:风暴前夕", &chs), 1);
    }
}
