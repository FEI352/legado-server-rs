use crate::db::Database;
use crate::network_security;
use crate::url_encoding;
use base64::Engine;
use dashmap::DashMap;
use encoding_rs::Encoding;
use flate2::read::{GzDecoder, ZlibDecoder};
use futures::StreamExt;
use once_cell::sync::Lazy;
use rand::RngCore;
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE, COOKIE, LOCATION, REFERER, SET_COOKIE, USER_AGENT};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::Url;

const TICKET_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_INLINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_INLINE_PER_TICKET: usize = 16;
const MAX_REDIRECTS: usize = 6;
const CHROME_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const MULTIPART_TLDS: &[&str] = &[
    "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn", "ac.cn",
    "com.tw", "org.tw", "com.hk", "co.jp", "ne.jp",
    "co.uk", "com.au", "com.sg", "com.my", "com.br",
];
const SETTINGS_MARKER_KEYS: &[&str] = &[
    "tab", "sources", "server", "tone_id", "shuqi_tone_id", "pstyle", "proxy", "find_source",
];
const RESULT_CONTAINER_IDS: &[&str] = &[
    "source-settings-final-result", "source-settings-result", "bubble-settings-result",
];

static URL_IN_JSON_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"https?://[^\s"'<>\\`]+"#).unwrap());
static CHARSET_META_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"(?i)charset\s*=\s*["']?([A-Za-z0-9_\-]+)"#).unwrap());
static CSS_URL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"(?i)url\(\s*(['"]?)([^)'"]+)['"]?\s*\)"#).unwrap());
static HTML_ATTR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)\b(href|src|action|data)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap()
});

#[derive(Clone)]
pub struct ProxyTicket {
    pub source_id: String,
    pub domains: HashSet<String>,
    pub expires_at: Instant,
    pub inline: Arc<DashMap<String, String>>,
}

pub struct ProxiedResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    pub cache_headers: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct WebViewProxyService {
    pub db: Database,
    pub client: reqwest::Client,
    tickets: Arc<DashMap<String, ProxyTicket>>,
}

impl WebViewProxyService {
    pub fn new(db: Database) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(25))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("webview proxy client");
        Self {
            db,
            client,
            tickets: Arc::new(DashMap::new()),
        }
    }

    pub fn issue_ticket(&self, source_id: &str, source_json: &str, start_url: Option<&str>) -> String {
        let now = Instant::now();
        self.tickets.retain(|_, t| t.expires_at > now);

        let mut domains = HashSet::new();
        for m in URL_IN_JSON_RE.find_iter(source_json) {
            if let Ok(u) = Url::parse(m.as_str()) {
                if let Some(h) = u.host_str() {
                    domains.insert(registrable_domain(h));
                }
            }
        }
        if let Some(su) = start_url {
            if let Ok(u) = url_encoding::parse_tolerant_url(su) {
                if let Some(h) = u.host_str() {
                    domains.insert(registrable_domain(h));
                }
            }
        }

        let mut rnd = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut rnd);
        let token = hex::encode(rnd);
        self.tickets.insert(
            token.clone(),
            ProxyTicket {
                source_id: source_id.to_string(),
                domains,
                expires_at: now + TICKET_TTL,
                inline: Arc::new(DashMap::new()),
            },
        );
        token
    }

    pub fn revoke_ticket(&self, token: &str) {
        self.tickets.remove(token);
    }

    pub fn resolve_ticket(&self, token: &str, source_id: &str) -> Option<ProxyTicket> {
        let t = self.tickets.get(token)?.value().clone();
        if t.expires_at <= Instant::now() {
            self.tickets.remove(token);
            return None;
        }
        if t.source_id != source_id {
            return None;
        }
        Some(t)
    }

    pub fn register_inline_page(&self, source_id: &str, token: &str, data_url: &str) -> Result<String, String> {
        let ticket = self
            .resolve_ticket(token, source_id)
            .ok_or_else(|| "内置浏览器会话已失效".to_string())?;
        let trimmed = data_url.trim();
        let html = if let Some(rest) = trimmed.strip_prefix("data:") {
            let (meta, body) = rest.split_once(',').ok_or("无效的 data URL")?;
            if meta.to_ascii_lowercase().contains("base64") {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(body.trim())
                    .map_err(|e| format!("base64 解码失败: {e}"))?;
                if bytes.len() > MAX_INLINE_BYTES {
                    return Err("内联页面超出 4 MiB 上限".into());
                }
                String::from_utf8_lossy(&bytes).into_owned()
            } else {
                let decoded = percent_encoding::percent_decode_str(body).decode_utf8_lossy().into_owned();
                if decoded.len() > MAX_INLINE_BYTES {
                    return Err("内联页面超出 4 MiB 上限".into());
                }
                decoded
            }
        } else {
            return Err("仅支持 data:text/html 内联页面".into());
        };
        if ticket.inline.len() >= MAX_INLINE_PER_TICKET {
            ticket.inline.clear();
        }
        let mut rnd = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut rnd);
        let key = hex::encode(rnd);
        ticket.inline.insert(key.clone(), html);
        Ok(key)
    }

    pub fn open_inline_page(&self, source_id: &str, token: &str, key: &str, proxy_prefix: &str) -> Result<ProxiedResponse, String> {
        let ticket = self.resolve_ticket(token, source_id).ok_or("会话已失效")?;
        let raw_html = ticket.inline.get(key).map(|v| v.value().clone()).ok_or("内联页面不存在")?;
        let rewritten = rewrite_html(&raw_html, "https://inline.local/", proxy_prefix, token);
        Ok(ProxiedResponse {
            status: 200,
            content_type: "text/html; charset=UTF-8".into(),
            body: rewritten.into_bytes(),
            cache_headers: vec![],
        })
    }

    pub async fn fetch_proxied(
        &self,
        source_id: &str,
        token: &str,
        target_url: &str,
        method: reqwest::Method,
        body: Option<Vec<u8>>,
        req_content_type: Option<&str>,
        enforce_domain: bool,
        proxy_prefix: &str,
    ) -> Result<ProxiedResponse, String> {
        let ticket = self.resolve_ticket(token, source_id).ok_or("会话已失效")?;
        let mut cur = network_security::resolve_and_validate_safe_http_target(target_url, "内置浏览器")?;
        if enforce_domain && !ticket.domains.is_empty() {
            let host = cur.host_str().unwrap_or("");
            if !ticket.domains.contains(&registrable_domain(host)) {
                return Err(format!("域名 {host} 不在当前书源允许的白名单内"));
            }
        }

        let mut cur_method = method;
        let mut cur_body = body;
        let mut cur_ct = req_content_type.map(String::from);

        for _ in 0..=MAX_REDIRECTS {
            let mut hmap = HeaderMap::new();
            hmap.insert(USER_AGENT, HeaderValue::from_static(CHROME_UA));
            hmap.insert(reqwest::header::ACCEPT_LANGUAGE, HeaderValue::from_static("zh-CN,zh;q=0.9,en;q=0.8"));
            hmap.insert(reqwest::header::ACCEPT_ENCODING, HeaderValue::from_static("gzip, deflate"));
            if !enforce_domain {
                if let Some(h) = cur.host_str() {
                    if let Ok(hv) = HeaderValue::from_str(&format!("{}://{h}/", cur.scheme())) {
                        hmap.insert(REFERER, hv);
                    }
                }
            }
            let cookie = self.db.get_source_cookie(source_id, cur.as_str());
            if !cookie.is_empty() {
                if let Ok(hv) = HeaderValue::from_str(&cookie) {
                    hmap.insert(COOKIE, hv);
                }
            }
            if let Some(ct) = &cur_ct {
                if let Ok(hv) = HeaderValue::from_str(ct) {
                    hmap.insert(CONTENT_TYPE, hv);
                }
            }

            let mut req = self.client.request(cur_method.clone(), cur.clone()).headers(hmap);
            if let Some(b) = cur_body.clone() {
                req = req.body(b);
            }
            let resp = req.send().await.map_err(|e| format!("代理请求失败: {e}"))?;

            // Harvest Set-Cookie on every hop
            for sc in resp.headers().get_all(SET_COOKIE) {
                if let Ok(s) = sc.to_str() {
                    let _ = self.db.set_source_cookie_from_set_cookie(source_id, cur.as_str(), s);
                }
            }

            let status = resp.status();
            if status.is_redirection() {
                if let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()) {
                    let next = cur
                        .join(&url_encoding::encode_illegal_url_chars(loc.trim()))
                        .map_err(|e| format!("重定向地址无效: {e}"))?;
                    // Security fix over upstream: re-validate SSRF on EVERY redirect hop!
                    network_security::validate_safe_http_url(&next, "内置浏览器")?;
                    if status.as_u16() == 303 || ((status.as_u16() == 301 || status.as_u16() == 302) && cur_method == reqwest::Method::POST) {
                        cur_method = reqwest::Method::GET;
                        cur_body = None;
                        cur_ct = None;
                    }
                    cur = next;
                    continue;
                }
            }

            let resp_ct = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let ce = resp
                .headers()
                .get(reqwest::header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();

            let mut cache_headers = Vec::new();
            if !enforce_domain {
                for name in ["cache-control", "etag", "last-modified", "expires"] {
                    if let Some(v) = resp.headers().get(name).and_then(|v| v.to_str().ok()) {
                        cache_headers.push((name.to_string(), v.to_string()));
                    }
                }
            }

            let mut buf = Vec::new();
            let mut stream = resp.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let c = chunk.map_err(|e| e.to_string())?;
                if buf.len() + c.len() > MAX_BODY_BYTES {
                    return Err("代理响应超出 8 MiB 上限".into());
                }
                buf.extend_from_slice(&c);
            }
            let raw = decompress_bounded(&buf, &ce);
            let mime = resp_ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();

            if mime.is_empty() || mime.contains("html") {
                let text = decode_html(&raw, &resp_ct);
                let rewritten = rewrite_html(&text, cur.as_str(), proxy_prefix, token);
                return Ok(ProxiedResponse {
                    status: status.as_u16(),
                    content_type: "text/html; charset=UTF-8".into(),
                    body: rewritten.into_bytes(),
                    cache_headers: vec![],
                });
            }
            if mime.contains("css") {
                let text = decode_html(&raw, &resp_ct);
                let rewritten = rewrite_css(&text, cur.as_str(), proxy_prefix, token);
                return Ok(ProxiedResponse {
                    status: status.as_u16(),
                    content_type: "text/css; charset=UTF-8".into(),
                    body: rewritten.into_bytes(),
                    cache_headers,
                });
            }
            return Ok(ProxiedResponse {
                status: status.as_u16(),
                content_type: if resp_ct.is_empty() { "application/octet-stream".into() } else { resp_ct },
                body: raw,
                cache_headers,
            });
        }
        Err("重定向次数超过上限".into())
    }
}

pub fn normalize_settings_result(settings: &Map<String, Value>) -> Result<Value, String> {
    if settings.is_empty() {
        return Err("设置结果为空".into());
    }
    let has_marker = SETTINGS_MARKER_KEYS.iter().any(|k| settings.contains_key(*k));
    if !has_marker {
        return Err("设置结果无法识别".into());
    }
    let mut out = settings.clone();
    out.remove("_settings_nonce");
    if let Some(v) = out.get("shuqi_tone_id").and_then(Value::as_str) {
        if v.trim().is_empty() || v.trim() == "默认音色" {
            out.insert("shuqi_tone_id".into(), Value::String("multi_role".into()));
        }
    }
    if let Some(v) = out.get("pstyle").and_then(Value::as_str) {
        if v.trim().is_empty() {
            out.insert("pstyle".into(), Value::String("0".into()));
        }
    }
    let val = Value::Object(out);
    let encoded = serde_json::to_string(&val).map_err(|e| e.to_string())?;
    if encoded.len() > 64 * 1024 {
        return Err("设置结果超出 64 KiB 上限".into());
    }
    Ok(val)
}

pub fn registrable_domain(host: &str) -> String {
    let lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('.').collect();
    if parts.len() <= 2 {
        return lower;
    }
    let last2 = format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1]);
    if MULTIPART_TLDS.contains(&last2.as_str()) && parts.len() >= 3 {
        format!("{}.{last2}", parts[parts.len() - 3])
    } else {
        last2
    }
}

fn decompress_bounded(bytes: &[u8], content_encoding: &str) -> Vec<u8> {
    let is_gz = bytes.len() >= 2 && bytes[0] == 0x1F && bytes[1] == 0x8B;
    if is_gz || content_encoding.contains("gzip") {
        let mut out = Vec::new();
        if GzDecoder::new(bytes).take(MAX_BODY_BYTES as u64).read_to_end(&mut out).is_ok() && !out.is_empty() {
            return out;
        }
    } else if content_encoding.contains("deflate") {
        let mut out = Vec::new();
        if ZlibDecoder::new(bytes).take(MAX_BODY_BYTES as u64).read_to_end(&mut out).is_ok() && !out.is_empty() {
            return out;
        }
    }
    bytes.to_vec()
}

fn decode_html(bytes: &[u8], content_type: &str) -> String {
    let ct_cs = CHARSET_META_RE
        .captures(content_type)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    let sniff_cs = if ct_cs.is_none() {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
        CHARSET_META_RE.captures(&head).and_then(|c| c.get(1)).map(|m| m.as_str().to_string())
    } else {
        None
    };
    if let Some(enc) = ct_cs.or(sniff_cs).and_then(|l| Encoding::for_label(l.as_bytes())) {
        let (cow, _, _) = enc.decode(bytes);
        return cow.into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn absolutize_proxy_url(raw: &str, base_url: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.starts_with('#') {
        return None;
    }
    let low = t.to_ascii_lowercase();
    for skip in ["javascript:", "data:", "mailto:", "tel:", "blob:", "about:", "sms:", "legado:", "yuedu:"] {
        if low.starts_with(skip) {
            return None;
        }
    }
    let base = url_encoding::parse_tolerant_url(base_url).ok()?;
    let resolved = base.join(&url_encoding::encode_illegal_url_chars(t)).ok()?;
    if matches!(resolved.scheme(), "http" | "https") {
        Some(resolved.to_string())
    } else {
        None
    }
}

fn proxy_url(proxy_prefix: &str, endpoint: &str, token: &str, target: &str) -> String {
    let enc_u: String = url::form_urlencoded::byte_serialize(target.as_bytes()).collect();
    let enc_t: String = url::form_urlencoded::byte_serialize(token.as_bytes()).collect();
    format!("{proxy_prefix}/{endpoint}?t={enc_t}&u={enc_u}")
}

fn rewrite_css(css: &str, base_url: &str, proxy_prefix: &str, token: &str) -> String {
    CSS_URL_RE
        .replace_all(css, |caps: &regex::Captures<'_>| {
            let q = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let raw = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            if let Some(abs) = absolutize_proxy_url(raw, base_url) {
                format!("url({q}{}{q})", proxy_url(proxy_prefix, "res", token, &abs))
            } else {
                caps[0].to_string()
            }
        })
        .into_owned()
}

fn rewrite_html(raw_html: &str, base_url: &str, proxy_prefix: &str, token: &str) -> String {
    let rewritten_attrs = HTML_ATTR_RE
        .replace_all(raw_html, |caps: &regex::Captures<'_>| {
            let attr = &caps[1];
            let val = caps.get(2).or_else(|| caps.get(3)).map(|m| m.as_str()).unwrap_or("");
            if val.starts_with(proxy_prefix) {
                return caps[0].to_string();
            }
            let Some(abs) = absolutize_proxy_url(val, base_url) else {
                return caps[0].to_string();
            };
            let ep = if attr.eq_ignore_ascii_case("action") {
                "submit"
            } else if attr.eq_ignore_ascii_case("href") {
                if abs.to_ascii_lowercase().ends_with(".css") || abs.to_ascii_lowercase().ends_with(".ico") {
                    "res"
                } else {
                    "page"
                }
            } else {
                "res"
            };
            format!(r#"{attr}="{}""#, proxy_url(proxy_prefix, ep, token, &abs))
        })
        .into_owned();

    let base_js = serde_json::to_string(base_url).unwrap();
    let prefix_js = serde_json::to_string(proxy_prefix).unwrap();
    let token_js = serde_json::to_string(token).unwrap();

    let bootstrap = format!(
        r#"<script data-legado-proxy="bootstrap">
(function(){{
  var host = window.parent;
  window.__legadoHost = host;
  try {{ Object.defineProperty(window, 'top', {{ get: function(){{ return window; }} }}); }} catch(e) {{}}
  try {{ Object.defineProperty(window, 'parent', {{ get: function(){{ return window; }} }}); }} catch(e) {{}}
  try {{ Object.defineProperty(window, 'frameElement', {{ get: function(){{ return null; }} }}); }} catch(e) {{}}
  var BASE = {base_js}, PREFIX = {prefix_js}, TOKEN = {token_js};
  var origFetch = window.fetch;
  var _ckMap = Object.create(null);
  function _readCookies() {{
    var out = [];
    for (var k in _ckMap) {{ if (Object.prototype.hasOwnProperty.call(_ckMap, k)) out.push(k + '=' + _ckMap[k]); }}
    return out.join('; ');
  }}
  try {{
    Object.defineProperty(document, 'cookie', {{
      get: function(){{ return _readCookies(); }},
      set: function(v){{
        var s = String(v || '');
        var semi = s.indexOf(';');
        var pair = semi >= 0 ? s.slice(0, semi) : s;
        var eq = pair.indexOf('=');
        if (eq > 0) {{
          var k = pair.slice(0, eq).trim();
          var val = pair.slice(eq + 1).trim();
          _ckMap[k] = val;
          try {{
            if (typeof origFetch === 'function') {{
              origFetch(PREFIX + '/js-cookie?t=' + encodeURIComponent(TOKEN), {{
                method: 'POST',
                headers: {{ 'Content-Type': 'application/json' }},
                body: JSON.stringify({{ cookie: k + '=' + val, url: BASE }}),
                keepalive: true
              }}).catch(function(){{}});
            }}
          }} catch(_) {{}}
        }}
      }}
    }});
  }} catch(e) {{}}
  function px(ep, u) {{
    try {{
      var abs = new URL(u, BASE).href;
      if (!/^https?:\/\//i.test(abs)) return u;
      return PREFIX + '/' + ep + '?t=' + encodeURIComponent(TOKEN) + '&u=' + encodeURIComponent(abs);
    }} catch(_) {{ return u; }}
  }}
  try {{ host && host.postMessage({{ source: 'legado-webview', type: 'navigated', url: BASE }}, '*'); }} catch(e) {{}}
  if (origFetch) {{
    window.fetch = function(input, init) {{
      if (typeof input === 'string' && !input.startsWith(PREFIX)) input = px('res', input);
      return origFetch.call(this, input, init);
    }};
  }}
  var origOpen = XMLHttpRequest.prototype.open;
  XMLHttpRequest.prototype.open = function(m, u) {{
    if (typeof u === 'string' && !u.startsWith(PREFIX)) arguments[1] = px('res', u);
    return origOpen.apply(this, arguments);
  }};
  window.open = function(u) {{ if (u) location.href = px('page', u); return window; }};
  document.addEventListener('click', function(ev) {{
    var a = ev.target && ev.target.closest ? ev.target.closest('a[href]') : null;
    if (!a) return;
    var h = a.getAttribute('href') || '';
    if (/^(legado|yuedu):\/\//i.test(h)) {{
      ev.preventDefault();
      var qIdx = h.indexOf('?');
      var params = new URLSearchParams(qIdx >= 0 ? h.slice(qIdx + 1) : '');
      var src = params.get('src') || '';
      var low = h.toLowerCase();
      var kind = low.includes('booksource') ? 'bookSource' : low.includes('rsssource') ? 'rssSource' : (low.includes('replace') ? 'replaceRule' : (low.includes('httptts') ? 'httpTts' : 'auto'));
      if (src) host && host.postMessage({{ source: 'legado-webview', type: 'import-online', url: src, kind: kind }}, '*');
    }}
  }}, true);
}})();
</script>"#
    );

    let needs_collector = RESULT_CONTAINER_IDS.iter().any(|id| raw_html.contains(id));
    let collector = if needs_collector {
        r#"<script data-legado-proxy="settings-collector">
(function(){
  var IDS = ["source-settings-final-result", "source-settings-result", "bubble-settings-result"];
  var lastText = '';
  function report() {
    for (var i = 0; i < IDS.length; i++) {
      var el = document.getElementById(IDS[i]);
      if (!el) continue;
      var txt = (el.textContent || '').trim();
      if (!txt || txt === lastText) continue;
      try {
        var parsed = JSON.parse(decodeURIComponent(txt));
        lastText = txt;
        window.__legadoHost && window.__legadoHost.postMessage({ source: 'legado-webview', type: 'settings-result', resultId: IDS[i], settings: parsed }, '*');
      } catch(e) {
        try {
          var p2 = JSON.parse(txt);
          lastText = txt;
          window.__legadoHost && window.__legadoHost.postMessage({ source: 'legado-webview', type: 'settings-result', resultId: IDS[i], settings: p2 }, '*');
        } catch(_) {}
      }
    }
  }
  if (typeof MutationObserver !== 'undefined') {
    new MutationObserver(report).observe(document.documentElement || document, { subtree: true, childList: true, characterData: true });
  }
  window.addEventListener('DOMContentLoaded', report);
  window.addEventListener('load', report);
  window.addEventListener('beforeunload', report);
  setInterval(report, 1500);
})();
</script>"#
    } else {
        ""
    };

    let injected = format!("{bootstrap}{collector}");
    if let Some(pos) = rewritten_attrs.to_ascii_lowercase().find("<head") {
        if let Some(end_gt) = rewritten_attrs[pos..].find('>') {
            let insert_at = pos + end_gt + 1;
            return format!("{}{injected}{}", &rewritten_attrs[..insert_at], &rewritten_attrs[insert_at..]);
        }
    }
    format!("{injected}{rewritten_attrs}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_registrable_domain_and_settings_normalization() {
        assert_eq!(registrable_domain("m.book.example.com.cn"), "example.com.cn");
        assert_eq!(registrable_domain("api.sub.site.org"), "site.org");

        let mut m = Map::new();
        m.insert("tab".into(), Value::String("小说".into()));
        m.insert("_settings_nonce".into(), Value::String("123".into()));
        m.insert("shuqi_tone_id".into(), Value::String("默认音色".into()));
        m.insert("pstyle".into(), Value::String("".into()));
        let norm = normalize_settings_result(&m).unwrap();
        assert!(norm.get("_settings_nonce").is_none());
        assert_eq!(norm.get("shuqi_tone_id").and_then(Value::as_str), Some("multi_role"));
        assert_eq!(norm.get("pstyle").and_then(Value::as_str), Some("0"));
    }
}
