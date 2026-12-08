use crate::db::{now_ms, Database};
use crate::illustration_markup::escape_attribute;
use crate::js_sandbox::{JsExecutionContext, JsSandbox};
use crate::models::{
    HttpTts, TtsSessionChunkRequest, TtsSessionEvent, TtsSessionInfo, TtsSpeakRequest, TtsVoice,
};
use crate::network_security;
use crate::rule_runner::split_url_options;
use bytes::Bytes;
use dashmap::DashMap;
use futures::{SinkExt, StreamExt};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use rand::RngCore;
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

const EDGE_WSS_BASE: &str = "wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1";
const TRUSTED_CLIENT_TOKEN: &str = "6A5AA1D4EAFF4E9FB37E23D68491D6F4";
const SEC_MS_GEC_VERSION: &str = "1-143.0.3650.75";
const EDGE_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0";
const MAX_HTTP_TTS_BYTES: usize = 30 * 1024 * 1024;
const SESSION_IDLE_MS: i64 = 10 * 60 * 1000;
const SESSION_MAX_LIFE_MS: i64 = 6 * 60 * 60 * 1000;

static TEMPLATE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\{\{([\s\S]*?)\}\}").unwrap());

/// Valid 144-byte MPEG-2 Layer 3 48kbps 24kHz silent frame so <audio> starts immediately.
pub fn mp3_silence_preamble() -> Vec<u8> {
    let mut frame = vec![0u8; 144];
    frame[0] = 0xFF;
    frame[1] = 0xF3;
    frame[2] = 0x64;
    frame[3] = 0xC4;
    let tag = b"LAME3.100UUUUUUUUUUUU";
    frame[21..21 + tag.len()].copy_from_slice(tag);
    frame
}

pub fn default_voices() -> Vec<TtsVoice> {
    let raw = [
        ("zh-CN-XiaoxiaoNeural", "晓晓 (女 · 温柔自然)", "zh-CN", "Female", "普通话"),
        ("zh-CN-YunxiNeural", "云希 (男 · 阳光少年)", "zh-CN", "Male", "普通话"),
        ("zh-CN-YunjianNeural", "云健 (男 · 沉稳播音)", "zh-CN", "Male", "普通话"),
        ("zh-CN-XiaoyiNeural", "晓伊 (女 · 活泼甜美)", "zh-CN", "Female", "普通话"),
        ("zh-CN-YunyangNeural", "云扬 (男 · 新闻专业)", "zh-CN", "Male", "普通话"),
        ("zh-CN-liaoning-XiaobeiNeural", "晓北 (女 · 东北方言)", "zh-CN", "Female", "东北话"),
        ("zh-CN-shaanxi-XiaoniNeural", "晓妮 (女 · 陕西方言)", "zh-CN", "Female", "陕西话"),
        ("zh-TW-HsiaoChenNeural", "曉臻 (女 · 台灣國語)", "zh-TW", "Female", "台灣國語"),
        ("zh-TW-YunJheNeural", "雲哲 (男 · 台灣國語)", "zh-TW", "Male", "台灣國語"),
        ("zh-HK-HiuMaanNeural", "曉曼 (女 · 香港粵語)", "zh-HK", "Female", "香港粵語"),
        ("zh-HK-WanLungNeural", "雲龍 (男 · 香港粵語)", "zh-HK", "Male", "香港粵語"),
        ("en-US-JennyNeural", "Jenny (Female · US English)", "en-US", "Female", "English (US)"),
        ("en-US-GuyNeural", "Guy (Male · US English)", "en-US", "Male", "English (US)"),
    ];
    raw.into_iter()
        .map(|(id, name, lang, gender, locale_name)| TtsVoice {
            id: id.into(),
            name: name.into(),
            lang: lang.into(),
            gender: gender.into(),
            locale_name: locale_name.into(),
            engine: "edge".into(),
            description: None,
        })
        .collect()
}

pub fn generate_sec_ms_gec(unix_secs: u64) -> String {
    let mut ticks = unix_secs + 11_644_473_600u64;
    ticks -= ticks % 300;
    let file_time = ticks * 10_000_000u64;
    let mut h = Sha256::new();
    h.update(format!("{file_time}{TRUSTED_CLIENT_TOKEN}").as_bytes());
    hex::encode(h.finalize()).to_ascii_uppercase()
}

fn random_muid() -> String {
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b).to_ascii_uppercase()
}

fn has_enough_speech_chars(text: &str) -> bool {
    let count = text
        .chars()
        .filter(|&c| {
            !c.is_whitespace()
                && !c.is_ascii_punctuation()
                && !(('\u{2000}'..='\u{206F}').contains(&c)
                    || ('\u{3000}'..='\u{303F}').contains(&c)
                    || ('\u{FF00}'..='\u{FFEF}').contains(&c))
        })
        .count();
    count >= 2
}

fn xml_escape_ssml(s: &str) -> String {
    escape_attribute(s).replace('\'', "&apos;")
}

// ==================== EdgeTtsService ====================

#[derive(Clone)]
pub struct EdgeTtsService {
    cache: Arc<DashMap<String, Vec<u8>>>,
    http: reqwest::Client,
}

impl Default for EdgeTtsService {
    fn default() -> Self {
        Self::new()
    }
}

impl EdgeTtsService {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .build()
            .expect("tts http client");
        Self {
            cache: Arc::new(DashMap::new()),
            http,
        }
    }

    pub async fn synthesize(&self, text: &str, voice: &str, rate: i32, pitch: i32) -> Result<Vec<u8>, String> {
        let clean = text.trim();
        if !has_enough_speech_chars(clean) {
            return Ok(Vec::new());
        }
        let key = format!("{voice}:{rate}:{pitch}:{clean}");
        if let Some(hit) = self.cache.get(&key) {
            return Ok(hit.value().clone());
        }
        let mut out = Vec::new();
        let res = self.synthesize_stream(clean, voice, rate, pitch, |chunk| {
            out.extend_from_slice(chunk);
        }).await;
        res?;
        if self.cache.len() > 250 {
            self.cache.clear();
        }
        self.cache.insert(key, out.clone());
        Ok(out)
    }

    pub async fn synthesize_stream<F>(
        &self,
        text: &str,
        voice: &str,
        rate: i32,
        pitch: i32,
        mut on_chunk: F,
    ) -> Result<(), String>
    where
        F: FnMut(&[u8]),
    {
        let clean = text.trim();
        if !has_enough_speech_chars(clean) {
            return Ok(());
        }
        let mut emitted = 0usize;
        for attempt in 0..2 {
            match self.synthesize_stream_once(clean, voice, rate, pitch, |c| {
                emitted += c.len();
                on_chunk(c);
            }).await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    if attempt == 0 && emitted == 0 {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    async fn synthesize_stream_once<F>(
        &self,
        text: &str,
        voice: &str,
        rate: i32,
        pitch: i32,
        mut on_chunk: F,
    ) -> Result<(), String>
    where
        F: FnMut(&[u8]),
    {
        let now_secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let gec = generate_sec_ms_gec(now_secs);
        let conn_id = Uuid::new_v4().simple().to_string();
        let muid = random_muid();
        let ws_url = format!(
            "{EDGE_WSS_BASE}?TrustedClientToken={TRUSTED_CLIENT_TOKEN}&Sec-MS-GEC={gec}&Sec-MS-GEC-Version={SEC_MS_GEC_VERSION}&ConnectionId={conn_id}"
        );
        let mut req = ws_url.into_client_request().map_err(|e| e.to_string())?;
        let hdrs = req.headers_mut();
        hdrs.insert("User-Agent", HeaderValue::from_static(EDGE_UA));
        hdrs.insert("Origin", HeaderValue::from_static("chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold"));
        hdrs.insert("Pragma", HeaderValue::from_static("no-cache"));
        hdrs.insert("Cache-Control", HeaderValue::from_static("no-cache"));
        hdrs.insert("Accept-Language", HeaderValue::from_static("en-US,en;q=0.9"));
        hdrs.insert("Cookie", HeaderValue::from_str(&format!("muid={muid};")).unwrap());

        let (mut ws, _) = tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async(req),
        )
        .await
        .map_err(|_| "Edge TTS 连接超时".to_string())?
        .map_err(|e| format!("Edge TTS 连接失败: {e}"))?;

        let cfg_frame = "Content-Type:application/json; charset=utf-8\r\nPath:speech.config\r\n\r\n{\"context\":{\"synthesis\":{\"audio\":{\"metadataoptions\":{\"sentenceBoundaryEnabled\":\"false\",\"wordBoundaryEnabled\":\"false\"},\"outputFormat\":\"audio-24khz-48kbitrate-mono-mp3\"}}}}";
        ws.send(Message::Text(cfg_frame.into())).await.map_err(|e| e.to_string())?;

        let rate_str = if rate >= 0 { format!("+{rate}%") } else { format!("{rate}%") };
        let pitch_str = if pitch >= 0 { format!("+{pitch}Hz") } else { format!("{pitch}Hz") };
        let req_id = Uuid::new_v4().simple().to_string();
        let ssml_frame = format!(
            "X-RequestId:{req_id}\r\nContent-Type:application/ssml+xml\r\nPath:ssml\r\n\r\n<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='zh-CN'><voice name='{}'><prosody pitch='{pitch_str}' rate='{rate_str}' volume='+0%'>{}</prosody></voice></speak>",
            xml_escape_ssml(voice),
            xml_escape_ssml(text),
        );
        ws.send(Message::Text(ssml_frame.into())).await.map_err(|e| e.to_string())?;

        let read_fut = async {
            while let Some(msg) = ws.next().await {
                match msg.map_err(|e| e.to_string())? {
                    Message::Binary(bin) => {
                        if bin.len() >= 2 {
                            let hlen = u16::from_be_bytes([bin[0], bin[1]]) as usize;
                            let start = 2 + hlen;
                            if start < bin.len() {
                                on_chunk(&bin[start..]);
                            }
                        }
                    }
                    Message::Text(txt) => {
                        if txt.contains("Path:turn.end") {
                            let _ = ws.close(None).await;
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            Ok::<(), String>(())
        };
        tokio::time::timeout(Duration::from_secs(15), read_fut)
            .await
            .map_err(|_| "Edge TTS 合成超时".to_string())?
    }

    pub async fn synthesize_custom(
        &self,
        url_tpl: &str,
        text: &str,
        voice: &str,
        rate: i32,
        method: Option<&str>,
        header_json: Option<&str>,
        body_tpl: Option<&str>,
    ) -> Result<(Vec<u8>, String), String> {
        let speed = (1.0 + rate as f64 / 100.0).clamp(0.2, 4.0);
        let speed_s = format!("{speed:.2}");
        let enc_text: String = url::form_urlencoded::byte_serialize(text.as_bytes()).collect();
        let enc_voice: String = url::form_urlencoded::byte_serialize(voice.as_bytes()).collect();
        let final_url = url_tpl
            .replace("{{speakText}}", &enc_text)
            .replace("{{speakVoice}}", &enc_voice)
            .replace("{{speakSpeed}}", &speed_s);
        let target = network_security::resolve_and_validate_safe_http_target(&final_url, "自定义TTS")?;

        let mut hmap = HeaderMap::new();
        if let Some(hj) = header_json.filter(|s| !s.trim().is_empty()) {
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(hj) {
                for (k, v) in obj {
                    if let Some(s) = v.as_str() {
                        if let (Ok(hn), Ok(hv)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(s)) {
                            hmap.insert(hn, hv);
                        }
                    }
                }
            }
        }
        let m_str = method.unwrap_or(if body_tpl.is_some() { "POST" } else { "GET" });
        let m = reqwest::Method::from_bytes(m_str.to_ascii_uppercase().as_bytes()).unwrap_or(reqwest::Method::GET);
        let mut req = self.http.request(m.clone(), target).headers(hmap);
        if m != reqwest::Method::GET {
            if let Some(bt) = body_tpl {
                let b = bt
                    .replace("{{speakText}}", text)
                    .replace("{{speakVoice}}", voice)
                    .replace("{{speakSpeed}}", &speed_s);
                req = req.body(b);
            }
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("自定义 TTS 返回 HTTP {}", resp.status().as_u16()));
        }
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("audio/mpeg")
            .split(';')
            .next()
            .unwrap_or("audio/mpeg")
            .trim()
            .to_string();
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
        Ok((bytes, ct))
    }
}

// ==================== HttpTtsService ====================

#[derive(Clone)]
pub struct HttpTtsService {
    pub sandbox: JsSandbox,
    pub client: reqwest::Client,
}

impl HttpTtsService {
    pub fn new(sandbox: JsSandbox) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15))
            .build()
            .expect("http tts client");
        Self { sandbox, client }
    }

    fn render_template(
        &self,
        tpl: &str,
        text: &str,
        speed: f64,
        voice: &str,
        pitch: f64,
        js_lib: Option<&str>,
        url_encode_raw: bool,
    ) -> String {
        TEMPLATE_RE
            .replace_all(tpl, |caps: &regex::Captures<'_>| {
                let expr = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
                match expr {
                    "speakText" => {
                        if url_encode_raw {
                            url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
                        } else {
                            text.to_string()
                        }
                    }
                    "speakVoice" => {
                        if url_encode_raw {
                            url::form_urlencoded::byte_serialize(voice.as_bytes()).collect()
                        } else {
                            voice.to_string()
                        }
                    }
                    "speakSpeed" => format!("{speed}"),
                    "speakPitch" => format!("{pitch}"),
                    other => {
                        let mut b = Map::new();
                        b.insert("speakText".into(), Value::String(text.to_string()));
                        b.insert("speakSpeed".into(), Value::from(speed));
                        b.insert("speakVoice".into(), Value::String(voice.to_string()));
                        b.insert("speakPitch".into(), Value::from(pitch));
                        let mut ctx = JsExecutionContext {
                            js_lib: js_lib.unwrap_or("").to_string(),
                            ..Default::default()
                        };
                        self.sandbox.eval(other, &b, &mut ctx).unwrap_or_default()
                    }
                }
            })
            .into_owned()
    }

    pub async fn synthesize(
        &self,
        tts: &HttpTts,
        text: &str,
        speed: f64,
        voice: &str,
        pitch: f64,
    ) -> Result<(Vec<u8>, String, i64), String> {
        let (url_tpl, opts) = split_url_options(&tts.url);
        let rendered_url = self.render_template(&url_tpl, text, speed, voice, pitch, tts.js_lib.as_deref(), true);
        let target = network_security::resolve_and_validate_safe_http_target(&rendered_url, "HTTP TTS")?;

        let method_str = opts
            .as_ref()
            .map(|o| o.method.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(if opts.as_ref().and_then(|o| o.body.as_ref()).is_some() { "POST" } else { "GET" });
        let method = reqwest::Method::from_bytes(method_str.as_bytes()).unwrap_or(reqwest::Method::GET);

        let mut hmap = HeaderMap::new();
        if let Some(o) = &opts {
            for (k, v) in &o.headers {
                if k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("content-length") { continue; }
                let rv = self.render_template(v, text, speed, voice, pitch, tts.js_lib.as_deref(), false);
                if let (Ok(hn), Ok(hv)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(&rv)) {
                    hmap.insert(hn, hv);
                }
            }
        }
        if let Some(hdr_str) = tts.header.as_deref().filter(|s| !s.trim().is_empty()) {
            let rendered_hdr = self.render_template(hdr_str, text, speed, voice, pitch, tts.js_lib.as_deref(), false);
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&rendered_hdr) {
                for (k, v) in obj {
                    if k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("content-length") { continue; }
                    if let Some(s) = v.as_str() {
                        if let (Ok(hn), Ok(hv)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(s)) {
                            hmap.insert(hn, hv);
                        }
                    }
                }
            }
        }

        let rendered_body = opts
            .as_ref()
            .and_then(|o| o.body.as_deref())
            .map(|b| self.render_template(b, text, speed, voice, pitch, tts.js_lib.as_deref(), false));

        if method != reqwest::Method::GET && !hmap.contains_key(reqwest::header::CONTENT_TYPE) {
            if let Some(b) = rendered_body.as_deref() {
                let ct = if b.trim_start().starts_with('{') {
                    "application/json; charset=utf-8"
                } else {
                    "application/x-www-form-urlencoded; charset=utf-8"
                };
                hmap.insert(reqwest::header::CONTENT_TYPE, HeaderValue::from_static(ct));
            }
        }

        let mut req = self.client.request(method.clone(), target).headers(hmap);
        if method != reqwest::Method::GET {
            if let Some(b) = rendered_body {
                req = req.body(b);
            }
        }
        let resp = req.send().await.map_err(|e| format!("HTTP TTS 请求失败: {e}"))?;
        let status = resp.status();
        let resp_ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_string());

        let mut bytes = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let c = chunk.map_err(|e| e.to_string())?;
            if bytes.len() + c.len() > MAX_HTTP_TTS_BYTES {
                return Err("HTTP TTS 音频超出 30 MiB 上限".into());
            }
            bytes.extend_from_slice(&c);
        }

        if !status.is_success() {
            let snippet = String::from_utf8_lossy(&bytes[..bytes.len().min(300)]);
            return Err(format!("HTTP TTS 返回 {}: {}", status.as_u16(), snippet));
        }

        // Detect HTTP 200 JSON error payload
        let looks_audio = bytes.starts_with(b"ID3")
            || (bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0)
            || bytes.starts_with(b"RIFF")
            || bytes.starts_with(b"OggS");
        if !looks_audio && bytes.len() < 1024 {
            let s = String::from_utf8_lossy(&bytes);
            if s.trim_start().starts_with('{') && s.contains("\"message\"") {
                if let Ok(v) = serde_json::from_str::<Value>(&s) {
                    if let Some(msg) = v.get("message").and_then(Value::as_str) {
                        return Err(format!("HTTP TTS 错误: {msg}"));
                    }
                }
            }
        }

        let ct = resp_ct
            .filter(|c| !c.is_empty() && !c.contains("text/html"))
            .or_else(|| tts.content_type.clone().filter(|c| !c.trim().is_empty()))
            .unwrap_or_else(|| {
                if bytes.starts_with(b"RIFF") { "audio/wav".into() }
                else if bytes.starts_with(b"OggS") { "audio/ogg".into() }
                else { "audio/mpeg".into() }
            });
        let dur_ms = estimate_tts_duration_ms(&bytes, text);
        Ok((bytes, ct, dur_ms))
    }
}

pub fn estimate_tts_duration_ms(bytes: &[u8], text: &str) -> i64 {
    if bytes.len() > 44 && bytes.starts_with(b"RIFF") {
        let byte_rate = u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]) as i64;
        if byte_rate > 0 {
            return ((bytes.len() as i64 - 44) * 1000 / byte_rate).max(100);
        }
    }
    let mp3_ms = estimate_mp3_duration_ms(bytes);
    if mp3_ms > 0 {
        return mp3_ms;
    }
    (text.chars().count().max(1) as i64 * 260).max(300)
}

/// Frame-level MPEG 1/2/2.5 Layer III duration estimator.
pub fn estimate_mp3_duration_ms(bytes: &[u8]) -> i64 {
    const BITRATES_V1: [u32; 16] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
    const BITRATES_V2: [u32; 16] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0];
    const RATES_V1: [u32; 4] = [44100, 48000, 32000, 0];
    const RATES_V2: [u32; 4] = [22050, 24000, 16000, 0];
    const RATES_V25: [u32; 4] = [11025, 12000, 8000, 0];

    let mut i = 0usize;
    if bytes.len() >= 10 && &bytes[0..3] == b"ID3" {
        let sz = (((bytes[6] & 0x7F) as usize) << 21)
            | (((bytes[7] & 0x7F) as usize) << 14)
            | (((bytes[8] & 0x7F) as usize) << 7)
            | ((bytes[9] & 0x7F) as usize);
        i = (10 + sz).min(bytes.len());
    }
    let mut total_ms = 0.0f64;
    while i + 4 <= bytes.len() {
        if bytes[i] == 0xFF && (bytes[i + 1] & 0xE0) == 0xE0 {
            let ver = (bytes[i + 1] >> 3) & 0x03;
            let layer = (bytes[i + 1] >> 1) & 0x03;
            let br_idx = ((bytes[i + 2] >> 4) & 0x0F) as usize;
            let sr_idx = ((bytes[i + 2] >> 2) & 0x03) as usize;
            let pad = ((bytes[i + 2] >> 1) & 0x01) as usize;
            if ver != 1 && layer == 1 && br_idx > 0 && br_idx < 15 && sr_idx < 3 {
                let (br, sr, spf, mult) = if ver == 3 {
                    (BITRATES_V1[br_idx], RATES_V1[sr_idx], 1152.0f64, 144usize)
                } else if ver == 2 {
                    (BITRATES_V2[br_idx], RATES_V2[sr_idx], 576.0f64, 72usize)
                } else {
                    (BITRATES_V2[br_idx], RATES_V25[sr_idx], 576.0f64, 72usize)
                };
                if br > 0 && sr > 0 {
                    let flen = (mult * (br as usize) * 1000) / (sr as usize) + pad;
                    if flen >= 4 && i + flen <= bytes.len() {
                        total_ms += spf * 1000.0 / (sr as f64);
                        i += flen;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    total_ms.round() as i64
}

// ==================== Streaming TtsSessionService ====================

pub struct TtsSession {
    pub id: String,
    pub owner_id: String,
    pub created_at: i64,
    pub last_activity_at: AtomicI64,
    pub audio_attached: AtomicBool,
    pub paused: AtomicBool,
    pub closed: AtomicBool,
    pub audio_cursor_ms: AtomicI64,
    pub chunk_tx: mpsc::Sender<TtsSessionChunkRequest>,
    pub audio_tx: broadcast::Sender<Bytes>,
    pub event_tx: broadcast::Sender<TtsSessionEvent>,
    accepted_ids: Mutex<VecDeque<String>>,
}

#[derive(Clone)]
pub struct TtsSessionService {
    pub db: Database,
    pub edge: EdgeTtsService,
    pub http_tts: HttpTtsService,
    sessions: Arc<DashMap<String, Arc<TtsSession>>>,
}

impl TtsSessionService {
    pub fn new(db: Database, edge: EdgeTtsService, http_tts: HttpTtsService) -> Self {
        let svc = Self {
            db,
            edge,
            http_tts,
            sessions: Arc::new(DashMap::new()),
        };
        svc.spawn_reaper();
        svc
    }

    fn spawn_reaper(&self) {
        let sessions = self.sessions.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            loop {
                interval.tick().await;
                let now = now_ms();
                let expired: Vec<String> = sessions
                    .iter()
                    .filter(|e| {
                        let s = e.value();
                        now - s.created_at > SESSION_MAX_LIFE_MS
                            || (!s.audio_attached.load(Ordering::Relaxed)
                                && now - s.last_activity_at.load(Ordering::Relaxed) > SESSION_IDLE_MS)
                    })
                    .map(|e| e.key().clone())
                    .collect();
                for id in expired {
                    if let Some((_, s)) = sessions.remove(&id) {
                        s.closed.store(true, Ordering::SeqCst);
                        let _ = s.event_tx.send(TtsSessionEvent {
                            event_type: "stopped".into(),
                            session_id: s.id.clone(),
                            chunk_id: None,
                            chapter_index: -1,
                            paragraph_index: -1,
                            audio_end_ms: None,
                            duration_ms: None,
                            message: Some("idle_timeout".into()),
                        });
                    }
                }
            }
        });
    }

    pub fn create_session(&self, owner_id: &str) -> TtsSessionInfo {
        let id = Uuid::new_v4().to_string();
        let (chunk_tx, mut chunk_rx) = mpsc::channel::<TtsSessionChunkRequest>(48);
        let (audio_tx, _) = broadcast::channel::<Bytes>(128);
        let (event_tx, _) = broadcast::channel::<TtsSessionEvent>(64);
        let now = now_ms();
        let sess = Arc::new(TtsSession {
            id: id.clone(),
            owner_id: owner_id.to_string(),
            created_at: now,
            last_activity_at: AtomicI64::new(now),
            audio_attached: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            audio_cursor_ms: AtomicI64::new(0),
            chunk_tx,
            audio_tx,
            event_tx,
            accepted_ids: Mutex::new(VecDeque::with_capacity(512)),
        });
        self.sessions.insert(id.clone(), sess.clone());

        let this = self.clone();
        let sess_worker = sess.clone();
        tokio::spawn(async move {
            while let Some(req) = chunk_rx.recv().await {
                if sess_worker.closed.load(Ordering::SeqCst) {
                    break;
                }
                while sess_worker.paused.load(Ordering::SeqCst) {
                    if sess_worker.closed.load(Ordering::SeqCst) {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                sess_worker.last_activity_at.store(now_ms(), Ordering::Relaxed);
                let _ = sess_worker.event_tx.send(TtsSessionEvent {
                    event_type: "chunk_start".into(),
                    session_id: sess_worker.id.clone(),
                    chunk_id: Some(req.chunk_id.clone()),
                    chapter_index: req.chapter_index,
                    paragraph_index: req.paragraph_index,
                    audio_end_ms: None,
                    duration_ms: None,
                    message: None,
                });

                let synth = this.synthesize_chunk(&req).await;
                match synth {
                    Ok((bytes, dur_ms)) => {
                        if !bytes.is_empty() {
                            for part in bytes.chunks(8192) {
                                let _ = sess_worker.audio_tx.send(Bytes::copy_from_slice(part));
                            }
                        }
                        let end_ms = sess_worker.audio_cursor_ms.fetch_add(dur_ms, Ordering::SeqCst) + dur_ms;
                        let _ = sess_worker.event_tx.send(TtsSessionEvent {
                            event_type: "chunk_end".into(),
                            session_id: sess_worker.id.clone(),
                            chunk_id: Some(req.chunk_id.clone()),
                            chapter_index: req.chapter_index,
                            paragraph_index: req.paragraph_index,
                            audio_end_ms: Some(end_ms),
                            duration_ms: Some(dur_ms),
                            message: None,
                        });
                    }
                    Err(err) => {
                        let _ = sess_worker.event_tx.send(TtsSessionEvent {
                            event_type: "error".into(),
                            session_id: sess_worker.id.clone(),
                            chunk_id: Some(req.chunk_id.clone()),
                            chapter_index: req.chapter_index,
                            paragraph_index: req.paragraph_index,
                            audio_end_ms: None,
                            duration_ms: None,
                            message: Some(err),
                        });
                        this.close_session(&sess_worker.id, "tts_failed");
                        break;
                    }
                }
            }
        });

        TtsSessionInfo {
            audio_url: format!("/api/tts/session/{id}/audio"),
            events_url: format!("/api/tts/session/{id}/events"),
            session_id: id,
        }
    }

    async fn synthesize_chunk(&self, req: &TtsSessionChunkRequest) -> Result<(Vec<u8>, i64), String> {
        if req.http_tts_id.is_some() || req.engine == "http" {
            let id = req.http_tts_id.ok_or_else(|| "缺少 httpTtsId".to_string())?;
            let cfg = self.db.get_http_tts(id).map_err(|e| e.to_string())?.ok_or("HTTP TTS 配置不存在")?;
            let speed = (1.0 + req.rate as f64 / 100.0).clamp(0.2, 4.0);
            let pitch = (1.0 + req.pitch as f64 / 100.0).clamp(0.2, 4.0);
            let (b, _, dur) = self.http_tts.synthesize(&cfg, &req.text, speed, &req.voice, pitch).await?;
            return Ok((b, dur));
        }
        if req.engine == "custom" {
            let url = req.custom_url.as_deref().ok_or("缺少 customUrl")?;
            let (b, _) = self
                .edge
                .synthesize_custom(
                    url,
                    &req.text,
                    &req.voice,
                    req.rate,
                    req.custom_method.as_deref(),
                    req.custom_header.as_deref(),
                    req.custom_body.as_deref(),
                )
                .await?;
            let dur = estimate_tts_duration_ms(&b, &req.text);
            return Ok((b, dur));
        }
        let b = self.edge.synthesize(&req.text, &req.voice, req.rate, req.pitch).await?;
        let dur = estimate_tts_duration_ms(&b, &req.text);
        Ok((b, dur))
    }

    pub fn get_owned(&self, session_id: &str, owner_id: &str) -> Option<Arc<TtsSession>> {
        let s = self.sessions.get(session_id)?.value().clone();
        if s.owner_id == owner_id { Some(s) } else { None }
    }

    pub fn enqueue_chunk(
        &self,
        session_id: &str,
        owner_id: &str,
        req: TtsSessionChunkRequest,
    ) -> Result<bool, (&'static str, String)> {
        if req.text.trim().is_empty() || req.text.chars().count() > 20_000 {
            return Err(("invalid_text", "朗读文本无效或超出长度上限".into()));
        }
        if !matches!(req.engine.as_str(), "edge" | "custom" | "http") {
            return Err(("invalid_request", "不支持的朗读引擎".into()));
        }
        let Some(sess) = self.get_owned(session_id, owner_id) else {
            return Err(("tts_session_not_found", "朗读会话不存在".into()));
        };
        if sess.closed.load(Ordering::SeqCst) {
            return Err(("tts_session_not_found", "朗读会话已结束".into()));
        }
        sess.last_activity_at.store(now_ms(), Ordering::Relaxed);
        {
            let mut ids = sess.accepted_ids.lock();
            if ids.iter().any(|x| x == &req.chunk_id) {
                return Ok(true);
            }
            if ids.len() >= 512 {
                ids.pop_front();
            }
            ids.push_back(req.chunk_id.clone());
        }
        sess.chunk_tx
            .try_send(req)
            .map(|_| true)
            .map_err(|_| ("tts_session_busy", "朗读队列已满".into()))
    }

    pub fn control(&self, session_id: &str, owner_id: &str, action: &str) -> Result<bool, &'static str> {
        let Some(sess) = self.get_owned(session_id, owner_id) else {
            return Err("tts_session_not_found");
        };
        sess.last_activity_at.store(now_ms(), Ordering::Relaxed);
        match action {
            "pause" => {
                sess.paused.store(true, Ordering::SeqCst);
                let _ = sess.event_tx.send(TtsSessionEvent {
                    event_type: "paused".into(),
                    session_id: sess.id.clone(),
                    chunk_id: None,
                    chapter_index: -1,
                    paragraph_index: -1,
                    audio_end_ms: None,
                    duration_ms: None,
                    message: None,
                });
                Ok(true)
            }
            "resume" => {
                sess.paused.store(false, Ordering::SeqCst);
                let _ = sess.event_tx.send(TtsSessionEvent {
                    event_type: "resumed".into(),
                    session_id: sess.id.clone(),
                    chunk_id: None,
                    chapter_index: -1,
                    paragraph_index: -1,
                    audio_end_ms: None,
                    duration_ms: None,
                    message: None,
                });
                Ok(true)
            }
            "stop" => {
                self.close_session(session_id, "stopped");
                Ok(true)
            }
            _ => Err("invalid_tts_action"),
        }
    }

    pub fn close_session(&self, session_id: &str, reason: &str) {
        if let Some((_, sess)) = self.sessions.remove(session_id) {
            sess.closed.store(true, Ordering::SeqCst);
            let _ = sess.event_tx.send(TtsSessionEvent {
                event_type: "stopped".into(),
                session_id: sess.id.clone(),
                chunk_id: None,
                chapter_index: -1,
                paragraph_index: -1,
                audio_end_ms: None,
                duration_ms: None,
                message: Some(reason.to_string()),
            });
        }
    }

    pub async fn speak_once(&self, req: &TtsSpeakRequest) -> Result<(Vec<u8>, String), String> {
        if req.http_tts_id.is_some() || req.engine == "http" {
            let id = req.http_tts_id.ok_or("缺少 httpTtsId")?;
            let cfg = self.db.get_http_tts(id).map_err(|e| e.to_string())?.ok_or("HTTP TTS 配置不存在")?;
            let speed = (1.0 + req.rate as f64 / 100.0).clamp(0.2, 4.0);
            let pitch = (1.0 + req.pitch as f64 / 100.0).clamp(0.2, 4.0);
            let (b, ct, _) = self.http_tts.synthesize(&cfg, &req.text, speed, &req.voice, pitch).await?;
            return Ok((b, ct));
        }
        if req.engine == "custom" {
            let url = req.custom_url.as_deref().ok_or("缺少 customUrl")?;
            return self
                .edge
                .synthesize_custom(
                    url,
                    &req.text,
                    &req.voice,
                    req.rate,
                    req.custom_method.as_deref(),
                    req.custom_header.as_deref(),
                    req.custom_body.as_deref(),
                )
                .await;
        }
        let bytes = self.edge.synthesize(&req.text, &req.voice, req.rate, req.pitch).await?;
        Ok((bytes, "audio/mpeg".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_sec_ms_gec_and_mp3_silence_frame() {
        let gec = generate_sec_ms_gec(1_700_000_000);
        assert_eq!(gec.len(), 64);
        assert!(gec.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()));
        let frame = mp3_silence_preamble();
        assert_eq!(frame.len(), 144);
        assert_eq!(estimate_mp3_duration_ms(&frame), 24);
    }
}
