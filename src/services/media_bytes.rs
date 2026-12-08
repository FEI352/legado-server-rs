use axum::body::Body;
use axum::http::header::{ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_NONE_MATCH, RANGE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use flate2::read::GzDecoder;
use std::io::Read;
use std::path::Path;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio_util::io::ReaderStream;

pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
pub const MAX_AUDIO_BYTES: u64 = 200 * 1024 * 1024;

pub fn decompress_gzip_if_needed(bytes: &[u8], max_out: usize) -> Vec<u8> {
    if bytes.len() >= 2 && bytes[0] == 0x1F && bytes[1] == 0x8B {
        let dec = GzDecoder::new(bytes);
        let mut out = Vec::new();
        if dec.take(max_out as u64).read_to_end(&mut out).is_ok() && !out.is_empty() {
            return out;
        }
    }
    bytes.to_vec()
}

pub fn detect_image_content_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 12 {
        if bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml") {
            return Some("image/svg+xml");
        }
        return None;
    }
    if bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some("image/jpeg");
    }
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        return Some("image/png");
    }
    if bytes.starts_with(b"GIF") {
        return Some("image/gif");
    }
    if bytes.starts_with(b"BM") {
        return Some("image/bmp");
    }
    if bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && (&bytes[8..12] == b"avif" || &bytes[8..12] == b"avis") {
        return Some("image/avif");
    }
    None
}

pub fn looks_like_image(bytes: &[u8]) -> bool {
    matches!(
        detect_image_content_type(bytes),
        Some("image/jpeg" | "image/png" | "image/gif" | "image/bmp" | "image/webp")
    )
}

pub fn probe_image_size(bytes: &[u8]) -> Option<(i32, i32)> {
    if bytes.len() < 16 {
        return None;
    }
    // PNG
    if bytes.len() >= 24 && bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as i32;
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) as i32;
        if w > 0 && h > 0 { return Some((w, h)); }
    }
    // GIF
    if bytes.len() >= 10 && bytes.starts_with(b"GIF") {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as i32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as i32;
        if w > 0 && h > 0 { return Some((w, h)); }
    }
    // BMP
    if bytes.len() >= 26 && bytes.starts_with(b"BM") {
        let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
        let h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).abs();
        if w > 0 && h > 0 { return Some((w, h)); }
    }
    // WebP
    if bytes.len() >= 30 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        match &bytes[12..16] {
            b"VP8X" => {
                let w = 1 + ((bytes[24] as i32) | ((bytes[25] as i32) << 8) | ((bytes[26] as i32) << 16));
                let h = 1 + ((bytes[27] as i32) | ((bytes[28] as i32) << 8) | ((bytes[29] as i32) << 16));
                return Some((w, h));
            }
            b"VP8L" if bytes.len() >= 25 => {
                let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
                let w = ((bits & 0x3FFF) + 1) as i32;
                let h = (((bits >> 14) & 0x3FFF) + 1) as i32;
                return Some((w, h));
            }
            b"VP8 " => {
                let w = (u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF) as i32;
                let h = (u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF) as i32;
                if w > 0 && h > 0 { return Some((w, h)); }
            }
            _ => {}
        }
    }
    // JPEG SOF scan
    if bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF { i += 1; continue; }
            while i < bytes.len() && bytes[i] == 0xFF { i += 1; }
            if i >= bytes.len() { break; }
            let marker = bytes[i];
            i += 1;
            if marker == 0xD8 || marker == 0xD9 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
                continue;
            }
            if i + 2 > bytes.len() { break; }
            let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
            if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
                if i + 7 <= bytes.len() {
                    let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as i32;
                    let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as i32;
                    if w > 0 && h > 0 { return Some((w, h)); }
                }
                break;
            }
            if seg_len < 2 { break; }
            i += seg_len;
        }
    }
    None
}

// ==================== Audio Magic & Whitelist ====================

const AUDIO_WHITELIST: &[&str] = &[
    "audio/mpeg", "audio/mp3", "audio/mpeg3", "audio/x-mpeg",
    "audio/mp4", "audio/x-m4a", "audio/m4a", "video/mp4",
    "audio/aac", "audio/aacp", "audio/x-aac",
    "audio/ogg", "application/ogg", "audio/opus", "audio/vorbis",
    "audio/webm", "video/webm",
    "audio/wav", "audio/x-wav", "audio/wave", "audio/vnd.wave",
    "audio/flac", "audio/x-flac",
];

pub fn detect_audio_content_type(head: &[u8]) -> Option<&'static str> {
    if head.len() < 4 {
        return None;
    }
    if head.starts_with(b"ID3") || (head[0] == 0xFF && (head[1] & 0xE0) == 0xE0 && (head[1] & 0x06) != 0) {
        return Some("audio/mpeg");
    }
    if head[0] == 0xFF && (head[1] == 0xF1 || head[1] == 0xF9) {
        return Some("audio/aac");
    }
    if head.starts_with(b"OggS") {
        return Some("audio/ogg");
    }
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some("audio/webm");
    }
    if head.len() >= 8 && &head[4..8] == b"ftyp" {
        return Some("audio/mp4");
    }
    if head.starts_with(b"fLaC") {
        return Some("audio/flac");
    }
    if head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WAVE" {
        return Some("audio/wav");
    }
    if head.starts_with(b"MAC ") {
        return Some("audio/ape");
    }
    if head.starts_with(b"wvpk") {
        return Some("audio/wavpack");
    }
    None
}

pub fn looks_like_text_error_page(head: &[u8]) -> bool {
    let slice = &head[..head.len().min(256)];
    let s = String::from_utf8_lossy(slice);
    let t = s.trim_start();
    t.starts_with('<') || t.starts_with('{') || t.starts_with('[') || t.starts_with("<?xml")
}

pub fn validate_audio_bytes(head: &[u8], declared: Option<&str>) -> Result<String, String> {
    let detected = detect_audio_content_type(head);
    if detected.is_none() && looks_like_text_error_page(head) {
        return Err("上游返回了 HTML/JSON 错误页而非音频数据".into());
    }
    let ct = detected
        .map(String::from)
        .unwrap_or_else(|| {
            let norm = declared
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if norm.is_empty() { "application/octet-stream".into() } else { norm }
        });
    match ct.as_str() {
        "audio/ape" | "audio/x-ape" | "audio/x-monkeys-audio" => {
            return Err("不支持 APE 音频格式".into());
        }
        "audio/wavpack" => return Err("不支持 WavPack 音频格式".into()),
        "audio/x-tta" => return Err("不支持 TTA 音频格式".into()),
        _ => {}
    }
    if !AUDIO_WHITELIST.contains(&ct.as_str()) {
        return Err(format!("不支持的音频格式: {ct}"));
    }
    Ok(ct)
}

// ==================== ByteRangeServing (200 / 206 / 304 / 416) ====================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRangeResult {
    Range(u64, u64), // [start, end_exclusive)
    Unsatisfiable,
    FallbackFull,
}

pub fn parse_byte_range(header: &str, size: u64) -> ByteRangeResult {
    let trimmed = header.trim();
    let Some(spec) = trimmed.strip_prefix("bytes=").or_else(|| trimmed.strip_prefix("BYTES=")) else {
        return ByteRangeResult::FallbackFull;
    };
    let spec = spec.trim();
    if spec.is_empty() || spec.contains(',') {
        return ByteRangeResult::FallbackFull;
    }
    if size == 0 {
        return ByteRangeResult::Unsatisfiable;
    }
    let Some((start_s, end_s)) = spec.split_once('-') else {
        return ByteRangeResult::FallbackFull;
    };
    let start_s = start_s.trim();
    let end_s = end_s.trim();
    if start_s.is_empty() {
        let Ok(suffix) = end_s.parse::<u64>() else {
            return ByteRangeResult::FallbackFull;
        };
        if suffix == 0 {
            return ByteRangeResult::Unsatisfiable;
        }
        let start = size.saturating_sub(suffix);
        return ByteRangeResult::Range(start, size);
    }
    let Ok(start) = start_s.parse::<u64>() else {
        return ByteRangeResult::FallbackFull;
    };
    if start >= size {
        return ByteRangeResult::Unsatisfiable;
    }
    if end_s.is_empty() {
        return ByteRangeResult::Range(start, size);
    }
    let Ok(end_inc) = end_s.parse::<u64>() else {
        return ByteRangeResult::FallbackFull;
    };
    if end_inc < start {
        return ByteRangeResult::Unsatisfiable;
    }
    let end_exc = (end_inc.min(size - 1)) + 1;
    ByteRangeResult::Range(start, end_exc)
}

pub async fn respond_file_range(
    path: &Path,
    content_type: &str,
    req_headers: &HeaderMap,
    etag: Option<&str>,
    cache_control: Option<&str>,
) -> Response {
    if let Some(tag) = etag {
        if let Some(inm) = req_headers.get(IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
            if inm.contains(tag) {
                let mut builder = Response::builder()
                    .status(StatusCode::NOT_MODIFIED)
                    .header(ACCEPT_RANGES, "bytes")
                    .header(ETAG, format!("\"{tag}\""));
                if let Some(cc) = cache_control {
                    builder = builder.header(CACHE_CONTROL, cc);
                }
                return builder.body(Body::empty()).unwrap();
            }
        }
    }

    let Ok(meta) = tokio::fs::metadata(path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let size = meta.len();

    let range_hdr = req_headers.get(RANGE).and_then(|v| v.to_str().ok());
    let (status, start, end_exc) = match range_hdr.map(|h| parse_byte_range(h, size)) {
        Some(ByteRangeResult::Unsatisfiable) => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(ACCEPT_RANGES, "bytes")
                .header(CONTENT_RANGE, format!("bytes */{size}"))
                .body(Body::empty())
                .unwrap();
        }
        Some(ByteRangeResult::Range(s, e)) => (StatusCode::PARTIAL_CONTENT, s, e),
        _ => (StatusCode::OK, 0, size),
    };

    let Ok(mut file) = File::open(path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if start > 0 {
        if file.seek(SeekFrom::Start(start)).await.is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }
    let len = end_exc - start;
    let stream = ReaderStream::with_capacity(file.take(len), 64 * 1024);

    let mut builder = Response::builder()
        .status(status)
        .header(ACCEPT_RANGES, "bytes")
        .header(CONTENT_TYPE, content_type)
        .header(CONTENT_LENGTH, len.to_string());
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(CONTENT_RANGE, format!("bytes {}-{}/{}", start, end_exc - 1, size));
    }
    if let Some(tag) = etag {
        if let Ok(hv) = HeaderValue::from_str(&format!("\"{tag}\"")) {
            builder = builder.header(ETAG, hv);
        }
    }
    if let Some(cc) = cache_control {
        builder = builder.header(CACHE_CONTROL, cc);
    }
    builder.body(Body::from_stream(stream)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ranges_and_detects_png_and_mp3() {
        assert_eq!(parse_byte_range("bytes=0-99", 500), ByteRangeResult::Range(0, 100));
        assert_eq!(parse_byte_range("bytes=-50", 500), ByteRangeResult::Range(450, 500));
        assert_eq!(parse_byte_range("bytes=600-", 500), ByteRangeResult::Unsatisfiable);
        assert_eq!(parse_byte_range("bytes=0-1,2-3", 500), ByteRangeResult::FallbackFull);

        let mut png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        png.extend_from_slice(&320u32.to_be_bytes());
        png.extend_from_slice(&240u32.to_be_bytes());
        assert_eq!(detect_image_content_type(&png), Some("image/png"));
        assert_eq!(probe_image_size(&png), Some((320, 240)));

        assert_eq!(detect_audio_content_type(b"ID3\x03\x00\x00"), Some("audio/mpeg"));
        assert!(validate_audio_bytes(b"<html>404</html>", Some("audio/mpeg")).is_err());
    }
}
