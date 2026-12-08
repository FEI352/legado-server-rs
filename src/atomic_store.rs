use dashmap::DashMap;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

pub const BOOK_HASH_LENGTH: usize = 20;
pub const CHAPTER_HASH_LENGTH: usize = 20;
pub const CACHE_BOOK_NAME_MAX: usize = 60;
pub const CACHE_CHAPTER_TITLE_MAX: usize = 40;
pub const CACHE_UNNAMED: &str = "未命名";
pub const CACHE_SEGMENT_INDEX_WIDTH: usize = 8;
pub const CACHE_LAYOUT_KEY: &str = "cache_layout";
pub const CACHE_LAYOUT_VERSION: &str = "v3";
pub const CACHE_LAYOUT_VERSION_V2: &str = "v2";

#[derive(Debug, Clone, Default)]
pub struct PurgeResult {
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct MoveResult {
    pub files: usize,
    pub bytes: u64,
    pub skipped: usize,
    pub failed: usize,
}

#[derive(Debug, Clone, Default)]
pub struct CoverMigrationResult {
    pub renamed: usize,
    pub skipped: usize,
    pub failed: usize,
}

pub fn sha256_hex(input: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input);
    hex::encode(hasher.finalize())
}

pub fn sha256_str(input: &str) -> String {
    sha256_hex(input.as_bytes())
}

pub fn book_cache_hash(source_id: &str, book_url: &str) -> String {
    let h = sha256_str(&format!("{source_id}\n{}", book_url.trim()));
    h[..BOOK_HASH_LENGTH].to_string()
}

pub fn chapter_cache_hash(source_id: &str, book_url: &str, chapter_url: &str) -> String {
    let h = sha256_str(&format!(
        "{source_id}\n{}\n{}",
        book_url.trim(),
        chapter_url.trim()
    ));
    h[..CHAPTER_HASH_LENGTH].to_string()
}

pub fn book_cache_folder(name: Option<&str>, source_id: &str, book_url: &str) -> String {
    let safe = safe_name_or_none(name, CACHE_BOOK_NAME_MAX).unwrap_or_else(|| CACHE_UNNAMED.to_string());
    format!("{safe} ({})", book_cache_hash(source_id, book_url))
}

pub fn chapter_cache_folder(
    title: Option<&str>,
    source_id: &str,
    book_url: &str,
    chapter_url: &str,
) -> String {
    let safe = safe_name_or_none(title, CACHE_CHAPTER_TITLE_MAX)
        .unwrap_or_else(|| CACHE_UNNAMED.to_string());
    format!("{safe} ({})", chapter_cache_hash(source_id, book_url, chapter_url))
}

pub fn segment_prefix(segment_index: i32) -> String {
    format!("{:0width$}.", segment_index.max(0), width = CACHE_SEGMENT_INDEX_WIDTH)
}

pub fn segment_file_name(segment_index: i32, content_type: Option<&str>) -> String {
    format!("{}{}", segment_prefix(segment_index), content_extension(content_type))
}

pub fn cover_cache_file_name(name: Option<&str>, hash: &str, content_type: Option<&str>) -> String {
    cover_cache_file_name_by_ext(name, hash, content_extension(content_type))
}

pub fn cover_cache_file_name_by_ext(name: Option<&str>, hash: &str, ext: &str) -> String {
    let safe = safe_name_or_none(name, CACHE_BOOK_NAME_MAX).unwrap_or_else(|| CACHE_UNNAMED.to_string());
    format!("{safe} ({hash}).{ext}")
}

pub fn cache_safe_name(raw: Option<&str>, max_chars: usize) -> String {
    safe_name_or_none(raw, max_chars).unwrap_or_else(|| CACHE_UNNAMED.to_string())
}

fn safe_name_or_none(raw: Option<&str>, max_chars: usize) -> Option<String> {
    let s = raw?;
    let mut replaced = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_control() || matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            replaced.push('_');
        } else {
            replaced.push(ch);
        }
    }
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut name = collapsed.trim_end_matches(|c| c == '.' || c == ' ').to_string();
    if name.chars().count() > max_chars {
        name = name
            .chars()
            .take(max_chars)
            .collect::<String>()
            .trim_end_matches(|c| c == '.' || c == ' ')
            .to_string();
    }
    if name.is_empty() {
        return None;
    }
    if is_windows_reserved(&name) {
        name.push('_');
    }
    Some(name)
}

fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim().to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn content_extension(content_type: Option<&str>) -> &'static str {
    let ct = content_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match ct.as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/avif" => "avif",
        "image/bmp" => "bmp",
        "image/svg+xml" => "svg",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => "m4a",
        "video/mp4" => "mp4",
        "audio/aac" | "audio/aacp" => "aac",
        "audio/ogg" | "application/ogg" | "audio/opus" | "audio/vorbis" => "ogg",
        "audio/webm" | "video/webm" => "webm",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/flac" | "audio/x-flac" => "flac",
        _ => "bin",
    }
}

fn is_lower_hex(s: &str, min_len: usize, max_len: usize) -> bool {
    s.len() >= min_len
        && s.len() <= max_len
        && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub struct AtomicFileStore {
    pub root: PathBuf,
    book_dir_cache: DashMap<String, String>,
    chapter_dir_cache: DashMap<String, String>,
    flat_file_cache: DashMap<String, String>,
}

impl AtomicFileStore {
    pub fn new(root: PathBuf) -> Self {
        let _ = fs::create_dir_all(&root);
        let normalized = normalize_path(&root);
        Self {
            root: normalized,
            book_dir_cache: DashMap::new(),
            chapter_dir_cache: DashMap::new(),
            flat_file_cache: DashMap::new(),
        }
    }

    pub fn resolve(&self, relative: &str) -> Result<PathBuf, String> {
        let cleaned = relative.trim();
        if cleaned.is_empty() {
            return Err("缓存相对路径不得为空".into());
        }
        if cleaned.contains('\0') {
            return Err("缓存相对路径不得含空字节".into());
        }
        if cleaned.contains('\\') {
            return Err("缓存相对路径不得含反斜杠".into());
        }
        if cleaned.starts_with('/') {
            return Err("缓存相对路径不得以 / 开头".into());
        }
        if cleaned.len() >= 2 && cleaned.as_bytes()[0].is_ascii_alphabetic() && cleaned.as_bytes()[1] == b':' {
            return Err("缓存相对路径不得带盘符".into());
        }
        let segments: Vec<&str> = cleaned.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() || segments.iter().any(|&s| s == "." || s == "..") {
            return Err(format!("非法缓存相对路径: {relative}"));
        }
        let target = normalize_path(&self.root.join(cleaned));
        if !target.starts_with(&self.root) {
            return Err(format!("缓存路径越出根目录: {relative}"));
        }
        Ok(target)
    }

    pub fn resolve_opt(&self, relative: &str) -> Option<PathBuf> {
        self.resolve(relative).ok()
    }

    pub fn relative_of(&self, path: &Path) -> Option<String> {
        let norm = normalize_path(path);
        let rel = norm.strip_prefix(&self.root).ok()?;
        let s = rel.to_string_lossy().replace('\\', "/");
        if s.trim().is_empty() { None } else { Some(s) }
    }

    pub fn exists(&self, relative: &str) -> bool {
        self.resolve_opt(relative).map(|p| p.is_file()).unwrap_or(false)
    }

    pub fn size(&self, relative: &str) -> Option<u64> {
        let p = self.resolve_opt(relative)?;
        fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| m.len())
    }

    pub fn read(&self, relative: &str) -> Option<Vec<u8>> {
        let p = self.resolve_opt(relative)?;
        if p.is_file() { fs::read(p).ok() } else { None }
    }

    pub fn delete(&self, relative: &str) -> bool {
        self.resolve_opt(relative)
            .map(|p| fs::remove_file(p).is_ok())
            .unwrap_or(false)
    }

    pub fn write(&self, relative: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        let target = self.resolve(relative)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            let tmp = parent.join(format!("tmp_{}.part", Uuid::new_v4()));
            let res = (|| -> std::io::Result<()> {
                let mut f = File::create(&tmp)?;
                f.write_all(bytes)?;
                f.sync_data().ok();
                drop(f);
                fs::rename(&tmp, &target)?;
                Ok(())
            })();
            if let Err(e) = res {
                let _ = fs::remove_file(&tmp);
                return Err(e.to_string());
            }
        }
        Ok(target)
    }

    pub fn stage_temp_path(&self, relative_dir: &str) -> Result<(PathBuf, String), String> {
        let dir = relative_dir.trim().trim_matches('/');
        let resolved = self.resolve(dir)?;
        fs::create_dir_all(&resolved).map_err(|e| e.to_string())?;
        let tmp = resolved.join(format!("tmp_{}.part", Uuid::new_v4()));
        Ok((tmp, dir.to_string()))
    }

    pub fn commit_temp(&self, tmp: &Path, relative_dir: &str, file_name: &str) -> Result<String, String> {
        if file_name.trim().is_empty() || file_name == "." || file_name == ".." || file_name.contains('/') || file_name.contains('\\') {
            return Err("非法成品文件名".into());
        }
        let rel = if relative_dir.is_empty() {
            file_name.to_string()
        } else {
            format!("{relative_dir}/{file_name}")
        };
        let target = self.resolve(&rel)?;
        fs::rename(tmp, &target).map_err(|e| {
            let _ = fs::remove_file(tmp);
            e.to_string()
        })?;
        Ok(rel)
    }

    pub fn find_by_name_free(
        &self,
        book_hash: &str,
        chapter_hash: &str,
        segment_index: i32,
    ) -> Option<PathBuf> {
        let book = book_hash.trim().to_ascii_lowercase();
        let chapter = chapter_hash.trim().to_ascii_lowercase();
        if !is_lower_hex(&book, BOOK_HASH_LENGTH, BOOK_HASH_LENGTH)
            || !is_lower_hex(&chapter, CHAPTER_HASH_LENGTH, CHAPTER_HASH_LENGTH)
            || segment_index < 0
        {
            return None;
        }
        if let Some(found) = self.lookup_by_name_free(&book, &chapter, segment_index) {
            return Some(found);
        }
        self.book_dir_cache.remove(&book);
        self.chapter_dir_cache.remove(&format!("{book}\n{chapter}"));
        self.lookup_by_name_free(&book, &chapter, segment_index)
    }

    fn lookup_by_name_free(&self, book_hash: &str, chapter_hash: &str, segment_index: i32) -> Option<PathBuf> {
        let book_dir = self.find_book_dir(book_hash)?;
        let chapter_dir = self.find_chapter_dir(book_hash, chapter_hash, &book_dir)?;
        let prefix = segment_prefix(segment_index);
        for entry in fs::read_dir(&chapter_dir).ok()?.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
                    if fname.starts_with(&prefix) {
                        return Some(p);
                    }
                }
            }
        }
        None
    }

    fn find_book_dir(&self, book_hash: &str) -> Option<PathBuf> {
        if let Some(cached) = self.book_dir_cache.get(book_hash) {
            let p = self.root.join(cached.value());
            if p.is_dir() {
                return Some(p);
            }
            drop(cached);
            self.book_dir_cache.remove(book_hash);
        }
        let suffix = format!("({book_hash})");
        for entry in fs::read_dir(&self.root).ok()?.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    if name.to_ascii_lowercase().ends_with(&suffix) {
                        self.book_dir_cache.insert(book_hash.to_string(), name.to_string());
                        return Some(p);
                    }
                }
            }
        }
        None
    }

    fn find_chapter_dir(&self, book_hash: &str, chapter_hash: &str, book_dir: &Path) -> Option<PathBuf> {
        let key = format!("{book_hash}\n{chapter_hash}");
        if let Some(cached) = self.chapter_dir_cache.get(&key) {
            let p = book_dir.join(cached.value());
            if p.is_dir() {
                return Some(p);
            }
            drop(cached);
            self.chapter_dir_cache.remove(&key);
        }
        let suffix = format!("({chapter_hash})");
        for entry in fs::read_dir(book_dir).ok()?.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    if name.to_ascii_lowercase().ends_with(&suffix) {
                        self.chapter_dir_cache.insert(key, name.to_string());
                        return Some(p);
                    }
                }
            }
        }
        None
    }

    pub fn find_flat_by_name_free(&self, hash: &str) -> Option<PathBuf> {
        let marker = hash.trim().to_ascii_lowercase();
        if !is_lower_hex(&marker, BOOK_HASH_LENGTH, 64) {
            return None;
        }
        if let Some(cached) = self.flat_file_cache.get(&marker) {
            let p = self.root.join(cached.value());
            if p.is_file() {
                return Some(p);
            }
            drop(cached);
            self.flat_file_cache.remove(&marker);
        }
        let suffix = format!("({marker})");
        for entry in fs::read_dir(&self.root).ok()?.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
                    if stem.to_ascii_lowercase().ends_with(&suffix) {
                        self.flat_file_cache.insert(marker, name.to_string());
                        return Some(p);
                    }
                }
            }
        }
        None
    }

    pub fn total_bytes(&self) -> u64 {
        fn walk(dir: &Path) -> u64 {
            let mut sum = 0u64;
            let Ok(entries) = fs::read_dir(dir) else { return 0; };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    sum += walk(&p);
                } else if p.is_file() {
                    let is_part = p.file_name().and_then(|s| s.to_str()).map(|n| n.ends_with(".part")).unwrap_or(false);
                    if !is_part {
                        sum += e.metadata().map(|m| m.len()).unwrap_or(0);
                    }
                }
            }
            sum
        }
        walk(&self.root)
    }

    pub fn purge_all(&self) -> PurgeResult {
        fn walk_purge(dir: &Path, is_root: bool, res: &mut PurgeResult) {
            let Ok(entries) = fs::read_dir(dir) else { return; };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk_purge(&p, false, res);
                    let _ = fs::remove_dir(&p);
                } else if p.is_file() {
                    let sz = e.metadata().map(|m| m.len()).unwrap_or(0);
                    if fs::remove_file(&p).is_ok() {
                        res.files += 1;
                        res.bytes += sz;
                    }
                }
            }
            if !is_root {
                let _ = fs::remove_dir(dir);
            }
        }
        let mut res = PurgeResult::default();
        walk_purge(&self.root, true, &mut res);
        self.book_dir_cache.clear();
        self.chapter_dir_cache.clear();
        self.flat_file_cache.clear();
        res
    }
}

pub fn move_cache_root(from: &Path, to: &Path) -> MoveResult {
    let mut res = MoveResult::default();
    let _ = fs::create_dir_all(to);
    if !from.is_dir() {
        return res;
    }
    fn walk_move(root_from: &Path, cur: &Path, root_to: &Path, res: &mut MoveResult) {
        let Ok(entries) = fs::read_dir(cur) else { return; };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk_move(root_from, &p, root_to, res);
                let _ = fs::remove_dir(&p);
            } else if p.is_file() {
                let Ok(rel) = p.strip_prefix(root_from) else {
                    res.failed += 1;
                    continue;
                };
                let target = root_to.join(rel);
                if target.exists() {
                    res.skipped += 1;
                    continue;
                }
                let sz = e.metadata().map(|m| m.len()).unwrap_or(0);
                if let Some(parent) = target.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if fs::rename(&p, &target).is_ok()
                    || (fs::copy(&p, &target).is_ok() && fs::remove_file(&p).is_ok())
                {
                    res.files += 1;
                    res.bytes += sz;
                } else {
                    res.failed += 1;
                }
            }
        }
    }
    walk_move(from, from, to, &mut res);
    res
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_free_lookup_survives_renaming_chinese_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let store = AtomicFileStore::new(tmp.path().to_path_buf());
        let bfolder = book_cache_folder(Some("十日终焉"), "src1", "https://ex/b1");
        let cfolder = chapter_cache_folder(Some("第一章: 开始?"), "src1", "https://ex/b1", "https://ex/c1");
        let rel = format!("{bfolder}/{cfolder}/{}", segment_file_name(0, Some("image/webp")));
        store.write(&rel, b"hello").unwrap();
        let bh = book_cache_hash("src1", "https://ex/b1");
        let ch = chapter_cache_hash("src1", "https://ex/b1", "https://ex/c1");
        let found = store.find_by_name_free(&bh, &ch, 0).unwrap();
        assert_eq!(fs::read(found).unwrap(), b"hello");
    }

    #[test]
    fn sanitizes_windows_reserved_and_illegal_chars() {
        assert_eq!(cache_safe_name(Some("CON"), 60), "CON_");
        assert_eq!(cache_safe_name(Some("  foo/bar:baz... "), 60), "foo_bar_baz");
        assert_eq!(cache_safe_name(Some("   "), 60), CACHE_UNNAMED);
    }
}
