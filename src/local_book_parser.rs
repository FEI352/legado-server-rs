use crate::db::shelf::ParsedLocalBook;
use crate::illustration_markup::escape_attribute;
use encoding_rs::{GB18030, UTF_16BE, UTF_16LE};
use once_cell::sync::Lazy;
use regex::Regex;
use scraper::{Html, Selector};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use zip::ZipArchive;

const MAX_ZIP_UNCOMPRESSED_TOTAL: u64 = 256 * 1024 * 1024;
const MAX_ZIP_ENTRY_BYTES: u64 = 32 * 1024 * 1024;

static CHAPTER_HEADING_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:第[0-9一二三四五六七八九十百千万零两]+[章回节卷集幕计篇部]|Chapter\s+[0-9]+|引子|序言|序章|楔子|尾声|后记|番外|终章)(?:[^\r\n]{0,40})$"
    ).unwrap()
});
static FN_AUTHOR_RE1: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?:作者|著)[:：\s]+([^\s_\(\)\[\]《》【】]+)").unwrap());
static FN_AUTHOR_RE2: Lazy<Regex> = Lazy::new(|| Regex::new(r"[《【\[](.+?)[》】\]]\s*(?:作者|著)?[:：\s]*([^\s_\(\)\[\]《》【】]+)").unwrap());
static FN_AUTHOR_RE3: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(.+?)[_—\-\s]+(?:作者|著)?[:：\s]*([^\s_\(\)\[\]《》【】]+)$").unwrap());
static FN_AUTHOR_RE4: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(.+?)\s*\(([^\(\)]+)\)$").unwrap());

pub fn is_supported(filename: &str) -> bool {
    let lower = filename.trim().to_ascii_lowercase();
    lower.ends_with(".txt") || lower.ends_with(".text") || lower.ends_with(".epub")
}

pub fn parse_local_book(filename: &str, bytes: &[u8]) -> Result<ParsedLocalBook, String> {
    let lower = filename.trim().to_ascii_lowercase();
    if lower.ends_with(".epub") {
        return parse_epub(filename, bytes);
    }
    if lower.ends_with(".txt") || lower.ends_with(".text") {
        return Ok(parse_txt(filename, bytes));
    }
    if bytes.len() >= 2 && bytes[0] == 0x50 && bytes[1] == 0x4B {
        if let Ok(epub) = parse_epub(filename, bytes) {
            return Ok(epub);
        }
    }
    Ok(parse_txt(filename, bytes))
}

pub fn extract_title_and_author_from_filename(filename: &str) -> (String, Option<String>) {
    let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let stem = base.rsplit_once('.').map(|(s, _)| s).unwrap_or(base).trim();

    if let Some(caps) = FN_AUTHOR_RE1.captures(stem) {
        let author = caps.get(1).map(|m| m.as_str().trim().to_string());
        let remaining = FN_AUTHOR_RE1.replace(stem, "").trim().to_string();
        return (sanitize_title(&remaining), author.filter(|s| !s.is_empty()));
    }
    if let Some(caps) = FN_AUTHOR_RE2.captures(stem) {
        let title = caps.get(1).map(|m| m.as_str()).unwrap_or(stem);
        let author = caps.get(2).map(|m| m.as_str().trim().to_string());
        return (sanitize_title(title), author.filter(|s| !s.is_empty()));
    }
    if let Some(caps) = FN_AUTHOR_RE3.captures(stem) {
        let title = caps.get(1).map(|m| m.as_str()).unwrap_or(stem);
        let author = caps.get(2).map(|m| m.as_str().trim().to_string());
        return (sanitize_title(title), author.filter(|s| !s.is_empty()));
    }
    if let Some(caps) = FN_AUTHOR_RE4.captures(stem) {
        let title = caps.get(1).map(|m| m.as_str()).unwrap_or(stem);
        let author = caps.get(2).map(|m| m.as_str().trim().to_string());
        return (sanitize_title(title), author.filter(|s| !s.is_empty()));
    }
    (sanitize_title(stem), None)
}

fn sanitize_title(raw: &str) -> String {
    let s = raw
        .trim()
        .trim_start_matches(|c| matches!(c, '《' | '【' | '[' | '(' | ' '))
        .trim_end_matches(|c| matches!(c, '》' | '】' | ']' | ')' | ' '));
    if s.is_empty() { "未知书籍".to_string() } else { s.to_string() }
}

pub fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let (cow, _, _) = UTF_16BE.decode(&bytes[2..]);
        return cow.into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (cow, _, _) = UTF_16LE.decode(&bytes[2..]);
        return cow.into_owned();
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }
    let (gb, _, had_errors) = GB18030.decode(bytes);
    if !had_errors {
        return gb.into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn parse_txt(filename: &str, bytes: &[u8]) -> ParsedLocalBook {
    let (title, author) = extract_title_and_author_from_filename(filename);
    let text = decode_text(bytes).replace("\r\n", "\n").replace('\r', "\n");
    let mut chapters: Vec<(String, String)> = Vec::new();
    let mut current_title: Option<String> = None;
    let mut current_buf = String::new();
    let mut intro: Option<String> = None;

    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && CHAPTER_HEADING_RE.is_match(trimmed) {
            let body = current_buf.trim().to_string();
            if let Some(prev_title) = current_title.take() {
                chapters.push((prev_title, body));
            } else if !body.is_empty() {
                if intro.is_none() {
                    intro = Some(body.chars().take(300).collect());
                }
                chapters.push(("前言".to_string(), body));
            }
            current_title = Some(trimmed.to_string());
            current_buf.clear();
        } else {
            if !current_buf.is_empty() {
                current_buf.push('\n');
            }
            current_buf.push_str(line);
        }
    }
    if let Some(last_title) = current_title {
        chapters.push((last_title, current_buf.trim().to_string()));
    }

    if chapters.is_empty() {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            chapters = paginate_text(trimmed, 4000);
        } else {
            chapters.push(("正文".to_string(), String::new()));
        }
    }

    let svg = generate_svg_cover(&title, author.as_deref());
    ParsedLocalBook {
        title,
        author,
        intro,
        cover_bytes: Some(svg.into_bytes()),
        cover_content_type: Some("image/svg+xml".to_string()),
        chapters,
    }
}

fn paginate_text(text: &str, chunk_chars: usize) -> Vec<(String, String)> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= chunk_chars {
        return vec![("正文".to_string(), text.to_string())];
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut page = 1usize;
    while start < chars.len() {
        let max_end = (start + chunk_chars).min(chars.len());
        let mut end = max_end;
        if max_end < chars.len() {
            let half = start + chunk_chars / 2;
            if let Some(nl) = (half..max_end).rev().find(|&i| chars[i] == '\n') {
                end = nl + 1;
            }
        }
        let body: String = chars[start..end].iter().collect::<String>().trim().to_string();
        if !body.is_empty() {
            out.push((format!("第 {page} 节"), body));
            page += 1;
        }
        start = end;
    }
    if out.is_empty() {
        out.push(("正文".to_string(), text.trim().to_string()));
    }
    out
}

pub fn generate_svg_cover(title: &str, author: Option<&str>) -> String {
    const THEMES: &[(&str, &str)] = &[
        ("#1e293b", "#334155"),
        ("#1e1b4b", "#312e81"),
        ("#064e3b", "#065f46"),
        ("#4c1d95", "#5b21b6"),
        ("#7c2d12", "#9a3412"),
    ];
    let mut h: i32 = 0;
    for ch in title.chars() {
        h = h.wrapping_mul(31).wrapping_add(ch as i32);
    }
    let idx = (h.unsigned_abs() as usize) % THEMES.len();
    let (c1, c2) = THEMES[idx];
    let display_title: String = if title.chars().count() > 8 {
        format!("{}…", title.chars().take(7).collect::<String>())
    } else {
        title.to_string()
    };
    let display_author: String = author
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|a| a.chars().take(10).collect())
        .unwrap_or_else(|| "本地导入".to_string());
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="420" viewBox="0 0 300 420">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="{c1}"/><stop offset="100%" stop-color="{c2}"/></linearGradient></defs>
  <rect width="300" height="420" rx="12" fill="url(#g)"/>
  <rect x="20" y="20" width="260" height="380" rx="8" fill="none" stroke="rgba(255,255,255,0.22)" stroke-width="1.5"/>
  <text x="150" y="185" text-anchor="middle" fill="#f8fafc" font-family="sans-serif" font-size="28" font-weight="700">{t}</text>
  <text x="150" y="340" text-anchor="middle" fill="rgba(248,250,252,0.75)" font-family="sans-serif" font-size="16">{a}</text>
</svg>"##,
        t = escape_attribute(&display_title),
        a = escape_attribute(&display_author),
    )
}

fn normalize_zip_path(path: &str) -> String {
    let binding = path.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in binding.split('/') {
        match seg {
            "" | "." => {}
            ".." => { parts.pop(); }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn find_zip_entry<'a>(files: &'a HashMap<String, Vec<u8>>, path: &str) -> Option<&'a [u8]> {
    let norm = normalize_zip_path(path);
    if let Some(b) = files.get(&norm) {
        return Some(b.as_slice());
    }
    let lower = norm.to_ascii_lowercase();
    files
        .iter()
        .find(|(k, _)| k.to_ascii_lowercase() == lower)
        .map(|(_, v)| v.as_slice())
}

fn dir_of(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((d, _)) if !d.is_empty() => format!("{d}/"),
        _ => String::new(),
    }
}

#[derive(Clone)]
struct ManifestItem {
    id: String,
    href: String,
    media_type: String,
    properties: String,
}

pub fn parse_epub(filename: &str, bytes: &[u8]) -> Result<ParsedLocalBook, String> {
    let (fallback_title, fallback_author) = extract_title_and_author_from_filename(filename);
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("EPUB ZIP 打开失败: {e}"))?;
    let mut files: HashMap<String, Vec<u8>> = HashMap::new();
    let mut total_read = 0u64;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        if entry.is_dir() { continue; }
        let name = normalize_zip_path(entry.name());
        let mut buf = Vec::new();
        let mut limited = (&mut entry).take(MAX_ZIP_ENTRY_BYTES + 1);
        limited.read_to_end(&mut buf).map_err(|e| e.to_string())?;
        if buf.len() as u64 > MAX_ZIP_ENTRY_BYTES { continue; }
        total_read += buf.len() as u64;
        if total_read > MAX_ZIP_UNCOMPRESSED_TOTAL {
            return Err("EPUB 解压体积超出上限".into());
        }
        files.insert(name, buf);
    }

    let opf_path = find_zip_entry(&files, "META-INF/container.xml")
        .and_then(|b| std::str::from_utf8(b).ok())
        .and_then(extract_opf_path_from_container)
        .or_else(|| files.keys().find(|k| k.to_ascii_lowercase().ends_with(".opf")).cloned())
        .ok_or_else(|| "EPUB 缺少 OPF 清单文件".to_string())?;

    let opf_bytes = find_zip_entry(&files, &opf_path)
        .ok_or_else(|| format!("无法读取 OPF: {opf_path}"))?;
    let opf_xml = decode_text(opf_bytes);
    let opf_dir = dir_of(&opf_path);

    let (meta_title, meta_author, meta_desc, cover_meta_id, manifest, spine_ids, spine_toc_id) =
        parse_opf(&opf_xml, &opf_dir);

    let title = meta_title.filter(|s| !s.trim().is_empty()).unwrap_or(fallback_title);
    let author = meta_author.filter(|s| !s.trim().is_empty()).or(fallback_author);

    let cover_item = cover_meta_id
        .as_deref()
        .and_then(|cid| manifest.get(cid))
        .or_else(|| manifest.values().find(|m| m.properties.contains("cover-image")))
        .or_else(|| manifest.values().find(|m| m.id.eq_ignore_ascii_case("cover") && m.media_type.starts_with("image/")))
        .or_else(|| manifest.values().find(|m| m.href.to_ascii_lowercase().contains("cover") && m.media_type.starts_with("image/")));

    let (cover_bytes, cover_content_type) = match cover_item.and_then(|c| {
        find_zip_entry(&files, &c.href).map(|b| (b.to_vec(), c.media_type.clone()))
    }) {
        Some((b, ct)) => (Some(b), Some(if ct.is_empty() { "image/jpeg".into() } else { ct })),
        None => (
            Some(generate_svg_cover(&title, author.as_deref()).into_bytes()),
            Some("image/svg+xml".to_string()),
        ),
    };

    let mut chapters: Vec<(String, String)> = Vec::new();
    let ncx_item = spine_toc_id
        .as_deref()
        .and_then(|tid| manifest.get(tid))
        .or_else(|| manifest.values().find(|m| m.media_type.eq_ignore_ascii_case("application/x-dtbncx+xml") || m.href.to_ascii_lowercase().ends_with(".ncx")));
    if let Some(ncx) = ncx_item {
        if let Some(ncx_bytes) = find_zip_entry(&files, &ncx.href) {
            let ncx_xml = decode_text(ncx_bytes);
            let ncx_dir = dir_of(&ncx.href);
            for (ch_title, src) in parse_ncx_points(&ncx_xml, &ncx_dir) {
                if let Some(html_bytes) = find_zip_entry(&files, &src) {
                    let body = epub_html_to_text(&decode_text(html_bytes));
                    if !body.is_empty() { chapters.push((ch_title, body)); }
                }
            }
        }
    }
    if chapters.is_empty() {
        if let Some(nav) = manifest.values().find(|m| m.properties.split_whitespace().any(|p| p == "nav")) {
            if let Some(nav_bytes) = find_zip_entry(&files, &nav.href) {
                let nav_html = decode_text(nav_bytes);
                let nav_dir = dir_of(&nav.href);
                for (ch_title, href) in parse_epub3_nav(&nav_html, &nav_dir) {
                    if let Some(html_bytes) = find_zip_entry(&files, &href) {
                        let body = epub_html_to_text(&decode_text(html_bytes));
                        if !body.is_empty() { chapters.push((ch_title, body)); }
                    }
                }
            }
        }
    }
    if chapters.is_empty() {
        let mut idx = 1usize;
        for idref in &spine_ids {
            let Some(item) = manifest.get(idref) else { continue; };
            let Some(html_bytes) = find_zip_entry(&files, &item.href) else { continue; };
            let raw_html = decode_text(html_bytes);
            let body = epub_html_to_text(&raw_html);
            if body.is_empty() { continue; }
            let ch_title = extract_html_heading(&raw_html).unwrap_or_else(|| format!("第 {idx} 章"));
            chapters.push((ch_title, body));
            idx += 1;
        }
    }
    if chapters.is_empty() {
        chapters.push(("正文".to_string(), "本书正文内容解析为空或为纯图片。".to_string()));
    }

    Ok(ParsedLocalBook {
        title,
        author,
        intro: meta_desc,
        cover_bytes,
        cover_content_type,
        chapters,
    })
}

fn extract_opf_path_from_container(xml: &str) -> Option<String> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(quick_xml::events::Event::Empty(e)) | Ok(quick_xml::events::Event::Start(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();
                if local == "rootfile" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref().eq_ignore_ascii_case(b"full-path") {
                            let v = attr.unescape_value().ok()?.into_owned();
                            if !v.trim().is_empty() { return Some(normalize_zip_path(&v)); }
                        }
                    }
                }
            }
            Ok(quick_xml::events::Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    None
}

type OpfParsed = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    HashMap<String, ManifestItem>,
    Vec<String>,
    Option<String>,
);

fn parse_opf(xml: &str, opf_dir: &str) -> OpfParsed {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut title = None;
    let mut author = None;
    let mut desc = None;
    let mut cover_meta = None;
    let mut manifest = HashMap::new();
    let mut spine = Vec::new();
    let mut spine_toc = None;
    let mut cur_tag = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(quick_xml::events::Event::Start(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();
                if local == "spine" {
                    for a in e.attributes().flatten() {
                        if a.key.as_ref().eq_ignore_ascii_case(b"toc") {
                            if let Ok(v) = a.unescape_value() { spine_toc = Some(v.into_owned()); }
                        }
                    }
                } else if local == "meta" { parse_meta_cover(&e, &mut cover_meta); }
                else if local == "item" { parse_manifest_item(&e, opf_dir, &mut manifest); }
                else if local == "itemref" { parse_itemref(&e, &mut spine); }
                cur_tag = local;
            }
            Ok(quick_xml::events::Event::Empty(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();
                if local == "meta" { parse_meta_cover(&e, &mut cover_meta); }
                else if local == "item" { parse_manifest_item(&e, opf_dir, &mut manifest); }
                else if local == "itemref" { parse_itemref(&e, &mut spine); }
            }
            Ok(quick_xml::events::Event::Text(e)) => {
                if let Ok(t) = e.unescape() {
                    let s = t.trim();
                    if !s.is_empty() {
                        match cur_tag.as_str() {
                            "title" if title.is_none() => title = Some(s.to_string()),
                            "creator" if author.is_none() => author = Some(s.to_string()),
                            "description" if desc.is_none() => desc = Some(s.to_string()),
                            _ => {}
                        }
                    }
                }
            }
            Ok(quick_xml::events::Event::End(_)) => cur_tag.clear(),
            Ok(quick_xml::events::Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    (title, author, desc, cover_meta, manifest, spine, spine_toc)
}

fn parse_meta_cover(e: &quick_xml::events::BytesStart<'_>, cover_meta: &mut Option<String>) {
    let mut name = None;
    let mut content = None;
    for a in e.attributes().flatten() {
        let k = a.key.as_ref();
        if let Ok(v) = a.unescape_value() {
            if k.eq_ignore_ascii_case(b"name") { name = Some(v.into_owned()); }
            else if k.eq_ignore_ascii_case(b"content") { content = Some(v.into_owned()); }
        }
    }
    if name.as_deref().map(|n| n.eq_ignore_ascii_case("cover")).unwrap_or(false) {
        if let Some(c) = content.filter(|s| !s.trim().is_empty()) {
            *cover_meta = Some(c);
        }
    }
}

fn parse_manifest_item(e: &quick_xml::events::BytesStart<'_>, opf_dir: &str, manifest: &mut HashMap<String, ManifestItem>) {
    let mut id = String::new();
    let mut href = String::new();
    let mut media_type = String::new();
    let mut properties = String::new();
    for a in e.attributes().flatten() {
        let k = a.key.as_ref();
        if let Ok(v) = a.unescape_value() {
            if k.eq_ignore_ascii_case(b"id") { id = v.into_owned(); }
            else if k.eq_ignore_ascii_case(b"href") { href = v.into_owned(); }
            else if k.eq_ignore_ascii_case(b"media-type") { media_type = v.into_owned(); }
            else if k.eq_ignore_ascii_case(b"properties") { properties = v.into_owned(); }
        }
    }
    if !id.is_empty() && !href.is_empty() {
        let decoded = percent_encoding::percent_decode_str(&href).decode_utf8_lossy().into_owned();
        let full = normalize_zip_path(&format!("{opf_dir}{decoded}"));
        manifest.insert(id.clone(), ManifestItem { id, href: full, media_type, properties });
    }
}

fn parse_itemref(e: &quick_xml::events::BytesStart<'_>, spine: &mut Vec<String>) {
    for a in e.attributes().flatten() {
        if a.key.as_ref().eq_ignore_ascii_case(b"idref") {
            if let Ok(v) = a.unescape_value() {
                if !v.trim().is_empty() { spine.push(v.into_owned()); }
            }
        }
    }
}

fn parse_ncx_points(xml: &str, ncx_dir: &str) -> Vec<(String, String)> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut in_text = false;
    let mut cur_label = String::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(quick_xml::events::Event::Start(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();
                if local == "text" { in_text = true; cur_label.clear(); }
                else if local == "content" {
                    if let Some(src) = attr_val(&e, b"src") { push_ncx_point(&mut out, &cur_label, &src, ncx_dir); }
                }
            }
            Ok(quick_xml::events::Event::Empty(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();
                if local == "content" {
                    if let Some(src) = attr_val(&e, b"src") { push_ncx_point(&mut out, &cur_label, &src, ncx_dir); }
                }
            }
            Ok(quick_xml::events::Event::Text(e)) if in_text => {
                if let Ok(t) = e.unescape() { cur_label.push_str(&t); }
            }
            Ok(quick_xml::events::Event::End(e)) => {
                let local = String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase();
                if local == "text" { in_text = false; }
            }
            Ok(quick_xml::events::Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    out
}

fn attr_val(e: &quick_xml::events::BytesStart<'_>, key: &[u8]) -> Option<String> {
    for a in e.attributes().flatten() {
        if a.key.as_ref().eq_ignore_ascii_case(key) {
            return a.unescape_value().ok().map(|v| v.into_owned());
        }
    }
    None
}

fn push_ncx_point(out: &mut Vec<(String, String)>, label: &str, src: &str, dir: &str) {
    let bare = src.split('#').next().unwrap_or(src);
    let decoded = percent_encoding::percent_decode_str(bare).decode_utf8_lossy().into_owned();
    let full = normalize_zip_path(&format!("{dir}{decoded}"));
    if !full.is_empty() {
        let t = label.trim();
        out.push((if t.is_empty() { "章节".into() } else { t.to_string() }, full));
    }
}

fn parse_epub3_nav(html_str: &str, nav_dir: &str) -> Vec<(String, String)> {
    let doc = Html::parse_document(html_str);
    let sel = Selector::parse("nav a[href]").unwrap();
    let mut out = Vec::new();
    for a in doc.select(&sel) {
        let Some(href) = a.value().attr("href") else { continue; };
        let bare = href.split('#').next().unwrap_or(href);
        let decoded = percent_encoding::percent_decode_str(bare).decode_utf8_lossy().into_owned();
        let full = normalize_zip_path(&format!("{nav_dir}{decoded}"));
        let title = a.text().collect::<String>().trim().to_string();
        if !full.is_empty() {
            out.push((if title.is_empty() { "章节".into() } else { title }, full));
        }
    }
    out
}

fn extract_html_heading(raw_html: &str) -> Option<String> {
    let doc = Html::parse_document(raw_html);
    for sel_str in ["h1", "h2", "title"] {
        if let Ok(sel) = Selector::parse(sel_str) {
            if let Some(el) = doc.select(&sel).next() {
                let t = el.text().collect::<String>().trim().to_string();
                if !t.is_empty() && t.chars().count() <= 40 { return Some(t); }
            }
        }
    }
    None
}

pub fn epub_html_to_text(raw_html: &str) -> String {
    static STRIP_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?is)<(?:script|style|head|title)[^>]*>[\s\S]*?</(?:script|style|head|title)>").unwrap()
    });
    static BLOCK_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)<(?:/?(?:p|div|h[1-6]|tr|li|blockquote|section|article)\b[^>]*|br\s*/?)>").unwrap()
    });
    static TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]+>").unwrap());

    let no_head = STRIP_RE.replace_all(raw_html, "");
    let with_nl = BLOCK_RE.replace_all(&no_head, "\n");
    let plain = TAG_RE.replace_all(&with_nl, "");
    let unescaped = crate::rule_runner::html_unescape(&plain);
    unescaped
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_txt_chapters_and_gb18030_and_svg_escaping() {
        let sample = "简介前言内容\n第一章 初遇\n正文第一段\n正文第二段\n第二章 启程\n新的旅程";
        let (encoded, _, _) = GB18030.encode(sample);
        let parsed = parse_local_book("《三体&星海》 作者：刘慈欣.txt", &encoded).unwrap();
        assert_eq!(parsed.title, "三体&星海");
        assert_eq!(parsed.author.as_deref(), Some("刘慈欣"));
        assert_eq!(parsed.chapters.len(), 3);
        assert_eq!(parsed.chapters[0].0, "前言");
        assert_eq!(parsed.chapters[1].0, "第一章 初遇");
        let svg = String::from_utf8(parsed.cover_bytes.unwrap()).unwrap();
        assert!(svg.contains("三体&amp;星海"));
    }
}
