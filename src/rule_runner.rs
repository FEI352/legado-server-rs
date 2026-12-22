use crate::services::page_cache::{FlightSlot, PageCacheService};
use crate::book_kind::BookKind;
use crate::content_processor;
use crate::db::shelf::sanitize_book_name;
use crate::db::Database;
use crate::header_merger;
use crate::illustration_markup::{mask_illustrations, restore_illustrations};
use crate::js_sandbox::{BookContext, JsExecutionContext, JsSandbox};
use crate::models::{
    AudioTrackSpec, BookDetails, Chapter, ChapterContent, ExploreCategory, SearchResult,
    SourceLoginActionResult, SourceLoginCheckResult, SourceLoginUiItem,
};
use crate::network_security;
use crate::url_encoding;
use base64::Engine;
use encoding_rs::Encoding;
use flate2::read::{GzDecoder, ZlibDecoder};
use futures::StreamExt;
use once_cell::sync::Lazy;
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use scraper::{ElementRef, Html, Selector};
use serde_json::{Map, Value};
use serde_json_path::JsonPath;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_REDIRECTS: usize = 3;

static PAGE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\{\{\s*page\s*([+-]\s*\d+)?\s*\}\}").unwrap());
static INTERP_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\{\{(.*?)\}\}").unwrap());
static JSONPATH_LOOK_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^\.{0,2}[A-Za-z_][A-Za-z0-9_\-]*(\.[A-Za-z_][A-Za-z0-9_\-]*)*(\[(\*|\d+)?\])*$").unwrap()
});
static SCRIPT_STYLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)<(?:script|style)[^>]*>[\s\S]*?</(?:script|style)>").unwrap()
});
static DIV_BLOCK_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?is)<div\b[^>]*>[\s\S]*?</div>").unwrap());
static BR_P_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)<(?:br\s*/?|/?p\b[^>]*)>").unwrap());
static BR_P_DIV_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)<(?:br\s*/?|/?(?:p|div)\b[^>]*)>").unwrap());
static ANY_TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]+>").unwrap());
static SHORT_P_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?is)<p[^>]*>([\s\S]*?)</p>").unwrap());
static REPLACE_SPLIT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[\r\n]+|&&").unwrap());

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct RuleExecutionError(pub String);

#[derive(Debug, Clone, Default)]
pub struct UrlOptions {
    pub method: String,
    pub body: Option<String>,
    pub headers: Vec<(String, String)>,
    pub charset: Option<String>,
    pub web_view: bool,
}

pub fn render_url(template: &str, keyword: &str, source_url: &str, page: i32) -> String {
    let encoded_key: String = url::form_urlencoded::byte_serialize(keyword.as_bytes()).collect();
    let step1 = PAGE_RE.replace_all(template, |caps: &regex::Captures<'_>| {
        let delta: i32 = caps
            .get(1)
            .map(|m| {
                let compact: String = m.as_str().chars().filter(|c| !c.is_whitespace()).collect();
                compact.parse::<i32>().unwrap_or(0)
            })
            .unwrap_or(0);
        (page + delta).to_string()
    });
    step1
        .replace("{{key}}", &encoded_key)
        .replace("{{keyword}}", &encoded_key)
        .replace("<key>", &encoded_key)
        .replace("{{source.key}}", &encoded_key)
        .replace("{{source.bookSourceUrl}}", source_url)
        .replace("{{cookie.removeCookie(source.key)}}", "")
}

pub fn split_url_options(value: &str) -> (String, Option<UrlOptions>) {
    let Some(pos) = value.find(",{") else {
        return (value.to_string(), None);
    };
    let url_part = value[..pos].trim().to_string();
    let json_part = value[pos + 1..].trim();
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(json_part) else {
        return (value.to_string(), None);
    };
    let method = obj
        .get("method")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "GET".to_string());
    let body = obj.get("body").and_then(|v| match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(_) | Value::Array(_) => serde_json::to_string(v).ok(),
        _ => None,
    });
    let mut headers = Vec::new();
    if let Some(Value::Object(hobj)) = obj.get("headers") {
        for (k, v) in hobj {
            if let Some(s) = v.as_str() {
                headers.push((k.clone(), s.to_string()));
            } else if v.is_number() || v.is_boolean() {
                headers.push((k.clone(), v.to_string()));
            }
        }
    } else if let Some(Value::String(hstr)) = obj.get("headers") {
        headers = parse_header_map(hstr);
    }
    let charset = obj
        .get("charset")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let web_view = obj.get("webView").and_then(Value::as_bool).unwrap_or(false);
    (
        url_part,
        Some(UrlOptions {
            method,
            body,
            headers,
            charset,
            web_view,
        }),
    )
}

pub fn parse_header_map(raw: &str) -> Vec<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) {
        let mut out = Vec::new();
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                out.push((k, s.to_string()));
            } else if v.is_number() || v.is_boolean() {
                out.push((k, v.to_string()));
            }
        }
        return out;
    }
    parse_loose_header_map(trimmed)
}

fn parse_loose_header_map(raw: &str) -> Vec<(String, String)> {
    let inner = raw.trim().trim_start_matches('{').trim_end_matches('}').trim();
    if inner.is_empty() {
        return Vec::new();
    }
    let mut entries = Vec::new();
    let chars: Vec<char> = inner.chars().collect();
    let mut i = 0usize;
    let n = chars.len();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut parts = Vec::new();
    while i < n {
        let c = chars[i];
        if let Some(q) = quote {
            if c == '\\' && i + 1 < n {
                cur.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            cur.push(c);
        } else if c == '\'' || c == '"' {
            quote = Some(c);
            cur.push(c);
        } else if c == ',' || c == '\n' {
            if !cur.trim().is_empty() {
                parts.push(cur.trim().to_string());
            }
            cur.clear();
        } else {
            cur.push(c);
        }
        i += 1;
    }
    if !cur.trim().is_empty() {
        parts.push(cur.trim().to_string());
    }
    for part in parts {
        let pchars: Vec<char> = part.chars().collect();
        let mut q: Option<char> = None;
        let mut colon = None;
        for (idx, &ch) in pchars.iter().enumerate() {
            if let Some(qc) = q {
                if ch == qc { q = None; }
            } else if ch == '\'' || ch == '"' {
                q = Some(ch);
            } else if ch == ':' {
                colon = Some(idx);
                break;
            }
        }
        if let Some(ci) = colon {
            let k: String = pchars[..ci].iter().collect();
            let v: String = pchars[ci + 1..].iter().collect();
            let k_clean = k.trim().trim_matches(|c| c == '\'' || c == '"').trim();
            let v_clean = v.trim().trim_matches(|c| c == '\'' || c == '"').trim();
            if !k_clean.is_empty() {
                entries.push((k_clean.to_string(), v_clean.to_string()));
            }
        }
    }
    entries
}

pub fn data_url_payload(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if !trimmed.to_ascii_lowercase().starts_with("data:") {
        return None;
    }
    let without_scheme = &trimmed[5..];
    let (meta, rest) = without_scheme.split_once(',')?;
    let data_part = if let Some(opt_pos) = rest.rfind(",{") {
        &rest[..opt_pos]
    } else {
        rest
    };
    if meta.to_ascii_lowercase().contains("base64") {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data_part.trim())
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(data_part.trim()))
            .ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        Some(percent_encoding::percent_decode_str(data_part).decode_utf8_lossy().into_owned())
    }
}

pub fn absolutize_url(raw: &str, base: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("http://") || low.starts_with("https://") || low.starts_with("data:") {
        return trimmed.to_string();
    }
    if trimmed.starts_with("//") {
        return format!("https:{trimmed}");
    }
    let (url_part, opt_suffix) = match trimmed.find(",{") {
        Some(p) => (&trimmed[..p], Some(&trimmed[p..])),
        None => (trimmed, None),
    };
    let base_clean = base.split(",{").next().unwrap_or(base).trim();
    let resolved = url_encoding::parse_tolerant_url(base_clean)
        .ok()
        .and_then(|b| b.join(&url_encoding::encode_illegal_url_chars(url_part)).ok())
        .map(|u| u.to_string())
        .unwrap_or_else(|| url_part.to_string());
    match opt_suffix {
        Some(s) => format!("{resolved}{s}"),
        None => resolved,
    }
}

pub fn looks_like_json_path(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t.chars().any(|c| c.is_whitespace() || !c.is_ascii()) {
        return false;
    }
    t.starts_with('$') || t.starts_with("..") || t.contains("[*]") || JSONPATH_LOOK_RE.is_match(t)
}

pub fn normalize_json_path(path: &str) -> String {
    let t = path.trim();
    if t.starts_with('$') {
        t.to_string()
    } else if t.starts_with("..") {
        format!("${t}")
    } else if t.starts_with('.') {
        format!("${t}")
    } else {
        format!("$.{t}")
    }
}

pub fn apply_regex_replace(input: &str, rule: &str) -> String {
    let parts: Vec<&str> = rule.split("##").collect();
    if parts.len() <= 1 {
        return input.to_string();
    }
    let mut cur = input.to_string();
    let mut i = 1usize;
    while i < parts.len() {
        let pat = parts[i];
        let repl = parts.get(i + 1).copied().unwrap_or("");
        if !pat.is_empty() {
            if let Ok(re) = Regex::new(pat) {
                cur = re.replace_all(&cur, repl).into_owned();
            } else if let Ok(re) = fancy_regex::Regex::new(pat) {
                cur = re.replace_all(&cur, repl).into_owned();
            }
        }
        i += 2;
    }
    cur
}

fn is_js_rule(rule: &str) -> bool {
    let t = rule.trim();
    t.starts_with("@js:") || t.starts_with("js:") || t.starts_with("@JS:") || t.starts_with("JS:") || t.contains("<js>")
}

fn find_postfix_js(rule: &str) -> Option<(String, String)> {
    let bytes = rule.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'\'' || b == b'"' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if i > 0 && b == b'@' && bytes[i..].len() >= 4 {
            let slice = &rule[i..];
            if slice.starts_with("@js:") || slice.starts_with("@JS:") {
                return Some((rule[..i].trim().to_string(), slice[4..].trim().to_string()));
            }
        }
        i += 1;
    }
    None
}

#[derive(Debug, Clone)]
pub struct NodeValue {
    pub html: Option<String>,
    pub json: Option<Value>,
    pub raw_text: Option<String>,
}

impl NodeValue {
    pub fn document(body: &str) -> Self {
        let trimmed = body.trim();
        if (trimmed.starts_with('{') || trimmed.starts_with('[')) && serde_json::from_str::<Value>(trimmed).is_ok() {
            let val = serde_json::from_str::<Value>(trimmed).ok();
            Self {
                html: None,
                json: val,
                raw_text: Some(body.to_string()),
            }
        } else {
            Self {
                html: Some(body.to_string()),
                json: None,
                raw_text: Some(body.to_string()),
            }
        }
    }

    pub fn from_json_value(v: Value) -> Self {
        Self {
            html: None,
            json: Some(v),
            raw_text: None,
        }
    }

    pub fn from_json_str(s: &str) -> Self {
        let val = serde_json::from_str::<Value>(s).unwrap_or_else(|_| Value::String(s.to_string()));
        Self {
            html: None,
            json: Some(val),
            raw_text: Some(s.to_string()),
        }
    }

    pub fn value_plain(&self, rule: &str) -> Option<String> {
        let t = rule.trim();
        if t.is_empty() {
            return None;
        }
        let or_parts = split_rule_outside_js(t, "||");
        if or_parts.len() > 1 {
            for part in or_parts {
                if let Some(v) = self.value_plain(&part) {
                    if !v.trim().is_empty() {
                        return Some(v);
                    }
                }
            }
            return None;
        }
        let and_parts = split_rule_outside_js(t, "&&");
        if and_parts.len() > 1 {
            let mut vals = Vec::new();
            for part in and_parts {
                if let Some(v) = self.value_plain(&part) {
                    let vt = v.trim();
                    if !vt.is_empty() {
                        vals.push(vt.to_string());
                    }
                }
            }
            return if vals.is_empty() { None } else { Some(vals.join("\n")) };
        }
        if self.json.is_some() {
            return self.value_json(t);
        }
        if self.html.is_some() {
            return self.value_html(t);
        }
        None
    }

    fn value_json(&self, rule: &str) -> Option<String> {
        let val = self.json.as_ref()?;
        let path_part = rule.split("##").next().unwrap_or(rule).trim();
        let interpolated = if path_part.contains("{{") {
            INTERP_RE
                .replace_all(path_part, |caps: &regex::Captures<'_>| {
                    let inner = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
                    let p = inner.split("##").next().unwrap_or(inner).trim();
                    let extracted = eval_json_path_str(val, p).unwrap_or_default();
                    apply_regex_replace(&extracted, inner)
                })
                .into_owned()
        } else {
            path_part.to_string()
        };
        if !looks_like_json_path(&interpolated) {
            return Some(apply_regex_replace(&interpolated, rule));
        }
        let extracted = eval_json_path_str(val, &interpolated)?;
        Some(apply_regex_replace(&extracted, rule))
    }

    fn value_html(&self, rule: &str) -> Option<String> {
        let html_str = self.html.as_deref()?;
        let cleaned = strip_html_rule_prefix(rule);
        let doc = Html::parse_fragment(html_str);
        let segments: Vec<&str> = cleaned.split('@').collect();
        let (sel_segs, last_seg) = if segments.len() == 1 {
            (&[][..], segments[0])
        } else {
            (&segments[..segments.len() - 1], segments[segments.len() - 1])
        };

        let mut elements: Vec<ElementRef<'_>> = Vec::new();
        let root_el = doc.root_element();
        if sel_segs.is_empty() {
            let raw_mode = last_seg.split("##").next().unwrap_or(last_seg).trim();
            if is_extractor_token(raw_mode) {
                elements.push(root_el);
                return extract_from_elements(&elements, last_seg);
            }
            let matched = select_legado_chain(vec![root_el], &[raw_mode]);
            if matched.is_empty() {
                return None;
            }
            let joined = matched
                .into_iter()
                .map(|e| element_text_without_review(e).trim().to_string())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if joined.is_empty() {
                return None;
            }
            return Some(apply_regex_replace(&joined, last_seg));
        }

        let matched = select_legado_chain(vec![root_el], sel_segs);
        if matched.is_empty() {
            return None;
        }
        extract_from_elements(&matched, last_seg)
    }

    pub fn eval_rule(
        &self,
        rule: &str,
        sandbox: &JsSandbox,
        exec_ctx: &mut JsExecutionContext,
        raw_body: Option<&str>,
        base_url: &str,
    ) -> Option<String> {
        let trimmed = rule.trim();
        if trimmed.is_empty() {
            return None;
        }

        // 0. Top-level combinators outside JS/quotes/templates
        let or_parts = split_rule_outside_js(trimmed, "||");
        if or_parts.len() > 1 {
            for part in or_parts {
                if let Some(v) = self.eval_rule(&part, sandbox, exec_ctx, raw_body, base_url) {
                    if !v.trim().is_empty() {
                        return Some(v);
                    }
                }
            }
            return None;
        }
        let and_parts = split_rule_outside_js(trimmed, "&&");
        if and_parts.len() > 1 {
            let mut vals = Vec::new();
            for part in and_parts {
                if let Some(v) = self.eval_rule(&part, sandbox, exec_ctx, raw_body, base_url) {
                    let vt = v.trim();
                    if !vt.is_empty() {
                        vals.push(vt.to_string());
                    }
                }
            }
            return if vals.is_empty() { None } else { Some(vals.join("\n")) };
        }

        // 1. Leading @js: or js:
        if trimmed.starts_with("@js:") || trimmed.starts_with("js:") || trimmed.starts_with("@JS:") || trimmed.starts_with("JS:") {
            let mut bindings = Map::new();
            let ctx_val = self.js_context_value(raw_body);
            bindings.insert("result".into(), ctx_val.clone());
            bindings.insert(
                "src".into(),
                raw_body.map(|s| Value::String(s.to_string())).unwrap_or(ctx_val),
            );
            bindings.insert("baseUrl".into(), Value::String(base_url.to_string()));
            return sandbox.eval(trimmed, &bindings, exec_ctx);
        }

        // 2. <js>...</js> with optional preRule and postRule
        if let Some(js_start) = trimmed.find("<js>") {
            if let Some(js_end_rel) = trimmed[js_start + 4..].find("</js>") {
                let js_end = js_start + 4 + js_end_rel;
                let pre = trimmed[..js_start].trim();
                let code = trimmed[js_start + 4..js_end].trim();
                let post = trimmed[js_end + 5..].trim();

                let intermediate = if !pre.is_empty() {
                    Value::String(self.value_plain(pre).unwrap_or_default())
                } else {
                    self.js_context_value(raw_body)
                };
                let mut bindings = Map::new();
                bindings.insert("result".into(), intermediate.clone());
                bindings.insert(
                    "src".into(),
                    raw_body.map(|s| Value::String(s.to_string())).unwrap_or(intermediate),
                );
                bindings.insert("baseUrl".into(), Value::String(base_url.to_string()));
                let evaluated = sandbox.eval(code, &bindings, exec_ctx)?;
                if !post.is_empty() {
                    return NodeValue::document(&evaluated).eval_rule(post, sandbox, exec_ctx, Some(&evaluated), base_url);
                }
                return Some(evaluated);
            }
        }

        // 3. Postfix <preRule>@js:<code>
        if let Some((pre, code)) = find_postfix_js(trimmed) {
            let inter = self.value_plain(&pre).unwrap_or_default();
            let mut bindings = Map::new();
            bindings.insert("result".into(), Value::String(inter.clone()));
            bindings.insert(
                "src".into(),
                Value::String(raw_body.unwrap_or(&inter).to_string()),
            );
            bindings.insert("baseUrl".into(), Value::String(base_url.to_string()));
            return sandbox.eval(&code, &bindings, exec_ctx).or(if inter.is_empty() { None } else { Some(inter) });
        }

        // 4. Inline {{...}} interpolation
        if trimmed.contains("{{") && trimmed.contains("}}") {
            let replaced = INTERP_RE
                .replace_all(trimmed, |caps: &regex::Captures<'_>| {
                    let inner = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
                    if inner.is_empty() {
                        return String::new();
                    }
                    if inner.starts_with('\'') || inner.starts_with('"') {
                        return sandbox.eval(inner, &Map::new(), exec_ctx).unwrap_or_default();
                    }
                    if !inner.contains("{{") {
                        if let Some(v) = self.eval_rule(inner, sandbox, exec_ctx, raw_body, base_url) {
                            return v;
                        }
                    }
                    self.value_plain(inner).unwrap_or_default()
                })
                .into_owned();
            return if replaced.trim().is_empty() { None } else { Some(replaced) };
        }

        // 5. Plain rule
        self.value_plain(trimmed)
    }

    fn js_context_value(&self, raw_body: Option<&str>) -> Value {
        if let Some(h) = &self.html {
            return Value::String(h.clone());
        }
        if let Some(raw) = &self.raw_text {
            return Value::String(raw.clone());
        }
        if let Some(j) = &self.json {
            return j.clone();
        }
        Value::String(raw_body.unwrap_or("").to_string())
    }
}

fn is_extractor_token(tok: &str) -> bool {
    matches!(
        tok,
        "text" | "html" | "textNodes" | "textNode" | "href" | "src" | "content" | "data-src" | "data-original" | "alt" | "title"
    )
}


fn element_text_without_review(el: ElementRef<'_>) -> String {
    let mut out = String::new();
    let mut skip_depth: Option<usize> = None;
    for node in el.descendants() {
        let depth = node.ancestors().count();
        if let Some(sd) = skip_depth {
            if depth > sd {
                continue;
            }
            skip_depth = None;
        }
        match node.value() {
            scraper::node::Node::Text(t) => out.push_str(t.text.as_ref()),
            scraper::node::Node::Element(e) => {
                let cls = e.attr("class").unwrap_or("");
                if cls.split_whitespace().any(|c| c.starts_with("review")) {
                    skip_depth = Some(depth);
                }
            }
            _ => {}
        }
    }
    out
}

fn extract_from_elements(elements: &[ElementRef<'_>], last_seg: &str) -> Option<String> {
    let raw_mode = last_seg.split("##").next().unwrap_or(last_seg).trim();
    let mode = if raw_mode.is_empty() { "text" } else { raw_mode };
    let mut vals = Vec::new();
    for el in elements {
        let v = match mode {
            "html" => el.inner_html(),
            "text" => element_text_without_review(el.clone()).trim().to_string(),
            "textNodes" | "textNode" => el
                .children()
                .filter_map(|c| c.value().as_text().map(|t| t.text.as_ref()))
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string(),
            attr => el.value().attr(attr).unwrap_or("").trim().to_string(),
        };
        if !v.is_empty() {
            vals.push(v);
        }
    }
    if vals.is_empty() {
        return None;
    }
    let joined = vals.join("\n");
    Some(apply_regex_replace(&joined, last_seg))
}

fn select_legado_chain<'a>(mut current: Vec<ElementRef<'a>>, segs: &[&str]) -> Vec<ElementRef<'a>> {
    for raw_seg in segs {
        let seg = raw_seg.trim();
        if seg.is_empty() {
            continue;
        }
        let mut next: Vec<ElementRef<'a>> = Vec::new();
        for el in current {
            if seg == "children" {
                for c in el.children() {
                    if let Some(ce) = ElementRef::wrap(c) {
                        next.push(ce);
                    }
                }
                continue;
            }
            // Handle !exclusion on segment (e.g. dd!0:1)
            let (base_seg, excluded) = parse_exclusion(seg);

            let mut matched = select_single_legado(el, base_seg);
            if !excluded.is_empty() {
                matched = matched
                    .into_iter()
                    .enumerate()
                    .filter(|(idx, _)| !excluded.contains(idx))
                    .map(|(_, e)| e)
                    .collect();
            }
            next.extend(matched);
        }
        current = next;
    }
    current
}

fn parse_exclusion(seg: &str) -> (&str, HashSet<usize>) {
    if let Some((base, ex)) = seg.split_once('!') {
        let set: HashSet<usize> = ex
            .split(':')
            .filter_map(|n| n.trim().parse::<usize>().ok())
            .collect();
        (base.trim(), set)
    } else {
        (seg, HashSet::new())
    }
}

fn strip_html_rule_prefix(rule: &str) -> &str {
    let mut s = rule.trim();
    loop {
        if let Some(r) = s.strip_prefix("@@") {
            s = r.trim();
        } else if let Some(r) = s.strip_prefix("@css:").or_else(|| s.strip_prefix("@CSS:")) {
            s = r.trim();
        } else {
            break;
        }
    }
    s
}

fn split_rule_outside_js(rule: &str, op: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let bytes = rule.as_bytes();
    let mut quote: Option<u8> = None;
    let mut brace_depth = 0usize;
    let mut i = 0usize;
    let mut last = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if !rule.is_char_boundary(i) {
            i += 1;
            continue;
        }
        let ch_len = rule[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                let next_len = rule[i + 1..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                i += 1 + next_len;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += ch_len;
            continue;
        }
        if b == b'\'' || b == b'"' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"{{") {
            brace_depth += 1;
            i += 2;
            continue;
        }
        if brace_depth > 0 && bytes[i..].starts_with(b"}}") {
            brace_depth -= 1;
            i += 2;
            continue;
        }
        if brace_depth == 0 {
            if bytes[i..].starts_with(b"<js>") {
                if let Some(end_rel) = rule[i + 4..].find("</js>") {
                    i = i + 4 + end_rel + 5;
                    continue;
                }
                break;
            }
            if b == b'@' && (rule[i..].starts_with("@js:") || rule[i..].starts_with("@JS:")) {
                break;
            }
            if (i == 0 || matches!(bytes[i - 1], b' ' | b'\n' | b'\t' | b'@'))
                && (rule[i..].starts_with("js:") || rule[i..].starts_with("JS:"))
            {
                break;
            }
            if rule[i..].starts_with(op) {
                parts.push(rule[last..i].trim().to_string());
                i += op.len();
                last = i;
                continue;
            }
        }
        i += ch_len;
    }
    parts.push(rule[last..].trim().to_string());
    parts
}

fn pick_nth_or_neg<'a>(all: Vec<ElementRef<'a>>, idx_str: &str) -> Option<Vec<ElementRef<'a>>> {
    let idx = idx_str.trim().parse::<isize>().ok()?;
    let len = all.len() as isize;
    let real_idx = if idx < 0 { len + idx } else { idx };
    if real_idx < 0 || real_idx >= len {
        return Some(Vec::new());
    }
    Some(all.into_iter().nth(real_idx as usize).into_iter().collect())
}

fn select_single_legado<'a>(el: ElementRef<'a>, seg: &str) -> Vec<ElementRef<'a>> {
    let seg = seg.trim();
    if seg.is_empty() {
        return Vec::new();
    }
    // text.<needle> -> match elements whose own text nodes contain <needle>
    if let Some(needle) = seg.strip_prefix("text.") {
        let needle = needle.trim();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for desc in el.descendants() {
            if let Some(child_el) = ElementRef::wrap(desc) {
                let own: String = child_el
                    .children()
                    .filter_map(|c| c.value().as_text().map(|t| t.text.as_ref()))
                    .collect();
                if own.contains(needle) {
                    out.push(child_el);
                }
            }
        }
        return out;
    }
    // id.<name>
    if let Some(id_name) = seg.strip_prefix("id.") {
        let css = format!("#{}", id_name.trim());
        return select_css(el, &css);
    }
    // class.<name>[.<N>]
    if let Some(rest) = seg.strip_prefix("class.") {
        let parts: Vec<&str> = rest.split('.').collect();
        if parts.len() == 2 {
            let all = select_css(el, &format!(".{}", parts[0].trim()));
            if let Some(picked) = pick_nth_or_neg(all, parts[1]) {
                return picked;
            }
        }
        return select_css(el, &format!(".{}", rest.trim().replace(' ', ".")));
    }
    // tag.<name>[.<N>]
    if let Some(rest) = seg.strip_prefix("tag.") {
        let parts: Vec<&str> = rest.split('.').collect();
        if parts.len() == 2 {
            let all = select_css(el, parts[0].trim());
            if let Some(picked) = pick_nth_or_neg(all, parts[1]) {
                return picked;
            }
        }
        return select_css(el, rest.trim());
    }
    // .<name>.<N>
    if let Some(rest) = seg.strip_prefix('.') {
        if let Some((cls, idx_str)) = rest.rsplit_once('.') {
            let all = select_css(el, &format!(".{cls}"));
            if let Some(picked) = pick_nth_or_neg(all, idx_str) {
                return picked;
            }
        }
    }
    // <tag>.<N>
    if let Some((tag, idx_str)) = seg.rsplit_once('.') {
        if !tag.is_empty() && tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            let all = select_css(el, tag);
            if let Some(picked) = pick_nth_or_neg(all, idx_str) {
                return picked;
            }
        }
    }
    select_css(el, seg)
}

fn select_css<'a>(el: ElementRef<'a>, css: &str) -> Vec<ElementRef<'a>> {
    let Ok(sel) = Selector::parse(css) else {
        return Vec::new();
    };
    let desc: Vec<ElementRef<'a>> = el.select(&sel).collect();
    if !desc.is_empty() {
        return desc;
    }
    if el.parent().is_some() && sel.matches(&el) {
        return vec![el];
    }
    Vec::new()
}

fn eval_json_path_str(root: &Value, path: &str) -> Option<String> {
    let norm = normalize_json_path(path);
    let jp = JsonPath::parse(&norm).ok()?;
    let nodes = jp.query(root).all();
    if nodes.is_empty() {
        return None;
    }
    if nodes.len() == 1 {
        return value_to_legado_string(nodes[0]);
    }
    let mut parts = Vec::new();
    for v in nodes {
        if let Some(s) = value_to_legado_string(v) {
            if !s.is_empty() {
                parts.push(s);
            }
        }
    }
    if parts.is_empty() { None } else { Some(parts.join("\n")) }
}

fn value_to_legado_string(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Array(arr) => {
            if arr.len() == 1 {
                return value_to_legado_string(&arr[0]);
            }
            if arr.iter().all(|x| x.is_string() || x.is_number() || x.is_boolean()) {
                let s = arr
                    .iter()
                    .filter_map(value_to_legado_string)
                    .collect::<Vec<_>>()
                    .join("\n");
                return Some(s);
            }
            serde_json::to_string(v).ok()
        }
        Value::Object(_) => serde_json::to_string(v).ok(),
    }
}

pub fn clean_content(raw: &str, base_url: Option<&str>) -> String {
    let (masked, slots) = mask_illustrations(raw, base_url);
    let pass1 = {
        let s = SCRIPT_STYLE_RE.replace_all(&masked, "");
        let s = DIV_BLOCK_RE.replace_all(&s, "");
        let s = BR_P_RE.replace_all(&s, "\n");
        let s = ANY_TAG_RE.replace_all(&s, "");
        let unescaped = html_unescape(&s);
        unescaped
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect::<Vec<_>>()
    };
    let lines = if pass1.is_empty() {
        let s = SCRIPT_STYLE_RE.replace_all(&masked, "");
        let s = BR_P_DIV_RE.replace_all(&s, "\n");
        let s = ANY_TAG_RE.replace_all(&s, "");
        let unescaped = html_unescape(&s);
        unescaped
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect::<Vec<_>>()
    } else {
        pass1
    };
    restore_illustrations(lines, &slots)
}

tokio::task_local! {
    pub static IS_BACKGROUND_FETCH: bool;
}

pub fn is_background_fetch() -> bool {
    IS_BACKGROUND_FETCH.try_with(|v| *v).unwrap_or(false)
}

struct WorkerJob {
    payload: Map<String, Value>,
    resp_tx: tokio::sync::oneshot::Sender<Result<Value, String>>,
}

struct WorkerDispatcher {
    high_tx: tokio::sync::mpsc::UnboundedSender<WorkerJob>,
    low_tx: tokio::sync::mpsc::UnboundedSender<WorkerJob>,
}

#[derive(Default)]
pub struct WebViewWorker {
    dispatcher: tokio::sync::Mutex<Option<(Vec<String>, WorkerDispatcher)>>,
    pub interactive_waiters: std::sync::atomic::AtomicUsize,
}

impl WebViewWorker {
    fn spawn_dispatcher(parts: Vec<String>) -> WorkerDispatcher {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (high_tx, mut high_rx) = tokio::sync::mpsc::unbounded_channel::<WorkerJob>();
        let (low_tx, mut low_rx) = tokio::sync::mpsc::unbounded_channel::<WorkerJob>();

        tokio::spawn(async move {
            let mut child_opt: Option<(
                tokio::process::ChildStdin,
                BufReader<tokio::process::ChildStdout>,
                tokio::process::Child,
                u64,
            )> = None;

            loop {
                let job = tokio::select! {
                    biased;
                    j = high_rx.recv() => {
                        match j {
                            Some(job) => job,
                            None => break,
                        }
                    }
                    j = low_rx.recv() => {
                        match j {
                            Some(job) => job,
                            None => break,
                        }
                    }
                };

                if job.resp_tx.is_closed() {
                    continue;
                }

                let mut result: Result<Value, String> = Err("WebView Worker 不可用".into());
                for attempt in 0..2 {
                    if child_opt.is_none() {
                        match tokio::process::Command::new(&parts[0])
                            .args(&parts[1..])
                            .stdin(std::process::Stdio::piped())
                            .stdout(std::process::Stdio::piped())
                            .stderr(std::process::Stdio::null())
                            .kill_on_drop(true)
                            .spawn()
                        {
                            Ok(mut child) => {
                                if let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) {
                                    child_opt = Some((stdin, BufReader::new(stdout), child, 1));
                                } else {
                                    let _ = child.kill().await;
                                    result = Err("WebView Worker 管道创建失败".into());
                                    break;
                                }
                            }
                            Err(e) => {
                                result = Err(format!("启动 WebView Worker 失败: {e}"));
                                break;
                            }
                        }
                    }

                    let (stdin, stdout, child, next_id) = child_opt.as_mut().unwrap();
                    let req_id = *next_id;
                    *next_id = next_id.wrapping_add(1);
                    let mut req_payload = job.payload.clone();
                    req_payload.insert("id".into(), Value::from(req_id));
                    let line = serde_json::to_string(&req_payload).unwrap() + "\n";

                    let write_ok = stdin.write_all(line.as_bytes()).await.is_ok() && stdin.flush().await.is_ok();
                    if !write_ok {
                        if let Some((_, _, mut old_child, _)) = child_opt.take() {
                            let _ = old_child.kill().await;
                        }
                        if attempt == 0 {
                            continue;
                        }
                        result = Err("WebView Worker 写入失败".into());
                        break;
                    }

                    // Exclusively owned stdout: read until matching req_id or timeout/EOF.
                    // Even if caller cancels resp_rx, we NEVER leave an unread response in stdout!
                    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
                    let mut got_match = false;
                    loop {
                        let mut resp_line = String::new();
                        let read_res = tokio::time::timeout_at(deadline, stdout.read_line(&mut resp_line)).await;
                        match read_res {
                            Ok(Ok(n)) if n > 0 => {
                                match serde_json::from_str::<Value>(resp_line.trim()) {
                                    Ok(v) => {
                                        if v.get("id").and_then(Value::as_u64) == Some(req_id) {
                                            result = Ok(v);
                                            got_match = true;
                                            break;
                                        }
                                        // Stale/out-of-sync line: keep draining until matching req_id
                                        continue;
                                    }
                                    Err(e) => {
                                        result = Err(format!("WebView Worker 返回非 JSON: {e}"));
                                        if let Some((_, _, mut old_child, _)) = child_opt.take() {
                                            let _ = old_child.kill().await;
                                        }
                                        break;
                                    }
                                }
                            }
                            _ => {
                                let _ = child;
                                if let Some((_, _, mut old_child, _)) = child_opt.take() {
                                    let _ = old_child.kill().await;
                                }
                                result = Err("WebView Worker 响应超时或退出".into());
                                break;
                            }
                        }
                    }

                    if got_match || attempt == 1 {
                        break;
                    }
                }

                let _ = job.resp_tx.send(result);
            }

            if let Some((_, _, mut old_child, _)) = child_opt.take() {
                let _ = old_child.kill().await;
            }
        });

        WorkerDispatcher { high_tx, low_tx }
    }

    async fn call_worker(
        &self,
        parts: &[String],
        payload_obj: &Map<String, Value>,
        interactive: bool,
    ) -> Result<Value, String> {
        let tx = {
            let mut guard = self.dispatcher.lock().await;
            let needs_init = match guard.as_ref() {
                Some((p, d)) => p != parts || d.high_tx.is_closed() || d.low_tx.is_closed(),
                None => true,
            };
            if needs_init {
                *guard = Some((parts.to_vec(), Self::spawn_dispatcher(parts.to_vec())));
            }
            let (_, d) = guard.as_ref().unwrap();
            if interactive {
                d.high_tx.clone()
            } else {
                d.low_tx.clone()
            }
        };

        let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
        tx.send(WorkerJob {
            payload: payload_obj.clone(),
            resp_tx,
        })
        .map_err(|_| "WebView Worker 队列已关闭".to_string())?;

        resp_rx
            .await
            .map_err(|_| "WebView Worker 请求被取消".to_string())?
    }
}

#[derive(Clone)]
pub struct RuleRunner {
    pub db: Database,
    pub default_headers: Vec<(String, String)>,
    pub client: reqwest::Client,
    pub webview_fetch_cmd: Option<String>,
    pub page_cache: PageCacheService,
    pub webview_worker: Arc<WebViewWorker>,
    pub webview_sources: Arc<dashmap::DashSet<String>>,
}

impl RuleRunner {
    pub fn new(db: Database, default_headers: Vec<(String, String)>) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("reqwest client");
        Self {
            db,
            default_headers,
            client,
            webview_fetch_cmd: None,
            page_cache: PageCacheService::in_memory(900),
            webview_worker: Arc::new(WebViewWorker::default()),
            webview_sources: Arc::new(dashmap::DashSet::new()),
        }
    }

    pub fn with_webview_fetch_cmd(mut self, cmd: Option<String>) -> Self {
        self.webview_fetch_cmd = cmd;
        self
    }

    pub fn with_page_cache(mut self, page_cache: PageCacheService) -> Self {
        self.page_cache = page_cache;
        self
    }

    pub fn is_webview_source(&self, source_id: &str, source_json: &str) -> bool {
        if self.webview_sources.contains(source_id) {
            return true;
        }
        source_json.contains("\"webView\": true") || source_json.contains("\"webView\":true")
    }

    pub fn sandbox(&self) -> JsSandbox {
        let runner = self.clone();
        let fetcher = Arc::new(move |url: &str, source_id: Option<&str>| -> Result<String, String> {
            run_async_blocking(async {
                runner
                    .fetch_url(url, source_id.unwrap_or(""), None, None)
                    .await
                    .map_err(|e| e.0)
            })
        });
        let extractor = Arc::new(|doc: &str, rule: &str| -> Option<String> {
            NodeValue::document(doc).value_plain(rule)
        });
        JsSandbox::new(Some(self.db.clone()), Some(fetcher), Some(extractor))
    }

    pub fn media_headers(&self, source_json: &str, source_id: &str) -> Vec<(String, String)> {
        let src_obj = serde_json::from_str::<Value>(source_json).ok();
        let src_headers = self.parse_source_headers(src_obj.as_ref(), source_id);
        header_merger::resolve_headers(&self.default_headers, &src_headers, &[])
    }

    fn parse_source_headers(&self, src_val: Option<&Value>, source_id: &str) -> Vec<(String, String)> {
        let mut layers: Vec<Vec<(String, String)>> = Vec::new();
        if let Some(h) = src_val
            .and_then(|v| v.get("header"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            layers.push(parse_header_map(h));
        }
        if !source_id.is_empty() {
            if let Ok(st) = self.db.get_source_login_state(source_id) {
                if let Some(lh) = st.login_header.as_deref().filter(|s| !s.trim().is_empty()) {
                    layers.push(parse_header_map(lh));
                }
            }
            let cookie = self.db.get_source_cookie(source_id, source_id);
            if !cookie.is_empty() {
                layers.push(vec![("Cookie".to_string(), cookie)]);
            }
        }
        let refs: Vec<&[(String, String)]> = layers.iter().map(|v| v.as_slice()).collect();
        header_merger::merge_layers(&refs)
    }

    pub async fn fetch_url(
        &self,
        raw_url: &str,
        source_id: &str,
        extra_source_headers: Option<&[(String, String)]>,
        keyword: Option<&str>,
    ) -> Result<String, RuleExecutionError> {
        let (url_part, opts) = split_url_options(raw_url.trim());
        let is_get = opts
            .as_ref()
            .map(|o| o.method.eq_ignore_ascii_case("GET"))
            .unwrap_or(true);
        let ttl = if is_get { self.page_cache.ttl_for_url(&url_part) } else { 0 };
        let mut _flight_guard = None;

        if is_get && ttl > 0 {
            if let Some(hit) = self.page_cache.get(source_id, &url_part, ttl) {
                return Ok(hit);
            }
            match self.page_cache.acquire_flight(source_id, &url_part) {
                FlightSlot::Waiter(notify) => {
                    let _ = tokio::time::timeout(Duration::from_secs(35), notify.notified()).await;
                    if let Some(hit) = self.page_cache.get(source_id, &url_part, ttl) {
                        return Ok(hit);
                    }
                }
                FlightSlot::Leader(g) => {
                    _flight_guard = Some(g);
                    if let Some(hit) = self.page_cache.get(source_id, &url_part, ttl) {
                        return Ok(hit);
                    }
                }
            }
        }

        let mut last_err = None;
        for attempt in 0..2 {
            match self
                .fetch_url_once(&url_part, opts.as_ref(), source_id, extra_source_headers, keyword)
                .await
            {
                Ok(body) => {
                    let is_spa_shell = body.len() < 32768
                        && body.contains("id=\"app\"")
                        && !body.contains("allCatalog");
                    if is_get && ttl > 0 && !looks_like_waf_body(&body) && !is_spa_shell {
                        self.page_cache.put(source_id, &url_part, &body);
                    }
                    return Ok(body);
                }
                Err(e) => {
                    let is_waf_err = e.0.contains("上游触发反爬");
                    last_err = Some(e);
                    if attempt == 0 && !is_waf_err {
                        continue;
                    }
                    break;
                }
            }
        }
        Err(last_err.unwrap_or_else(|| RuleExecutionError("网络请求失败".into())))
    }

    async fn fetch_url_once(
        &self,
        initial_url: &str,
        opts: Option<&UrlOptions>,
        source_id: &str,
        extra_source_headers: Option<&[(String, String)]>,
        keyword: Option<&str>,
    ) -> Result<String, RuleExecutionError> {
        let mut cur_url = network_security::resolve_and_validate_safe_http_target(initial_url, "书源")
            .map_err(RuleExecutionError)?;
        let method_str = opts.map(|o| o.method.as_str()).unwrap_or("GET");
        let method = reqwest::Method::from_bytes(method_str.as_bytes()).unwrap_or(reqwest::Method::GET);

        let url_headers = opts.map(|o| o.headers.as_slice()).unwrap_or(&[]);
        let src_headers = extra_source_headers.unwrap_or(&[]);
        let merged = header_merger::resolve_headers(&self.default_headers, src_headers, url_headers);

        if opts.map(|o| o.web_view).unwrap_or(false)
            && method == reqwest::Method::GET
            && self.webview_fetch_cmd.is_some()
        {
            return self.fetch_via_webview_cmd(cur_url.as_str(), source_id, &merged, !is_background_fetch()).await;
        }

        for _hop in 0..=MAX_REDIRECTS {
            let mut hmap = HeaderMap::new();
            for (k, v) in &merged {
                if let (Ok(hn), Ok(hv)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
                    hmap.insert(hn, hv);
                }
            }
            if !source_id.is_empty() && !hmap.contains_key(reqwest::header::COOKIE) {
                let c = self.db.get_source_cookie(source_id, cur_url.as_str());
                if !c.is_empty() {
                    if let Ok(hv) = HeaderValue::from_str(&c) {
                        hmap.insert(reqwest::header::COOKIE, hv);
                    }
                }
            }

            let mut req = self.client.request(method.clone(), cur_url.clone()).headers(hmap);
            if method != reqwest::Method::GET {
                if let Some(raw_body) = opts.and_then(|o| o.body.as_deref()) {
                    let rendered = match keyword {
                        Some(kw) => render_url(raw_body, kw, cur_url.as_str(), 1),
                        None => raw_body.to_string(),
                    };
                    let bytes = encode_with_charset(&rendered, opts.and_then(|o| o.charset.as_deref()));
                    req = req.body(bytes);
                }
            }

            let resp = req
                .send()
                .await
                .map_err(|e| RuleExecutionError(format!("请求失败: {e}")))?;

            // Harvest Set-Cookie
            if !source_id.is_empty() {
                for sc in resp.headers().get_all(reqwest::header::SET_COOKIE) {
                    if let Ok(s) = sc.to_str() {
                        let _ = self
                            .db
                            .set_source_cookie_from_set_cookie(source_id, cur_url.as_str(), s);
                    }
                }
            }

            let status = resp.status();
            if status.is_redirection() {
                if let Some(loc) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()) {
                    let next = cur_url
                        .join(&url_encoding::encode_illegal_url_chars(loc.trim()))
                        .map_err(|e| RuleExecutionError(format!("重定向地址无效: {e}")))?;
                    network_security::validate_safe_http_url(&next, "书源")
                        .map_err(RuleExecutionError)?;
                    cur_url = next;
                    continue;
                }
            }
            let content_encoding = resp
                .headers()
                .get(reqwest::header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            let header_charset = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .and_then(extract_charset_from_ct);

            let mut buf = Vec::new();
            let mut stream = resp.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let c = chunk.map_err(|e| RuleExecutionError(format!("读取响应失败: {e}")))?;
                if buf.len() + c.len() > MAX_BODY_BYTES {
                    return Err(RuleExecutionError("响应体积超出 2 MiB 上限".into()));
                }
                buf.extend_from_slice(&c);
            }

            let raw_bytes = decompress_if_needed(&buf, &content_encoding);
            let charset = opts.and_then(|o| o.charset.as_deref()).or(header_charset.as_deref());
            let decoded = decode_with_charset(&raw_bytes, charset);

            if is_waf_challenge(status.as_u16(), &decoded) {
                if method == reqwest::Method::GET && self.webview_fetch_cmd.is_some() {
                    return self.fetch_via_webview_cmd(cur_url.as_str(), source_id, &merged, !is_background_fetch()).await;
                }
                return Err(RuleExecutionError(format!("上游触发反爬/人机验证 (HTTP {})", status.as_u16())));
            }
            if !status.is_success() {
                return Err(RuleExecutionError(format!("上游返回 HTTP {}", status.as_u16())));
            }
            return Ok(decoded);
        }

        Err(RuleExecutionError("重定向次数超过上限".into()))
    }


    async fn fetch_via_webview_cmd(
        &self,
        url: &str,
        source_id: &str,
        merged_headers: &[(String, String)],
        interactive: bool,
    ) -> Result<String, RuleExecutionError> {
        struct InteractiveGuard<'a>(&'a std::sync::atomic::AtomicUsize, bool);
        impl<'a> Drop for InteractiveGuard<'a> {
            fn drop(&mut self) {
                if self.1 {
                    self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
        if interactive {
            self.webview_worker.interactive_waiters.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let _ig = InteractiveGuard(&self.webview_worker.interactive_waiters, interactive);
        let Some(cmd_str) = self.webview_fetch_cmd.as_deref() else {
            return Err(RuleExecutionError("未配置 WebView 抓取命令".into()));
        };
        let parts: Vec<String> = cmd_str.split_whitespace().map(String::from).collect();
        if parts.is_empty() {
            return Err(RuleExecutionError("WebView 抓取命令为空".into()));
        }
        let mut hdr_map = Map::new();
        for (k, v) in merged_headers {
            if !k.eq_ignore_ascii_case("cookie") {
                hdr_map.insert(k.clone(), Value::String(v.clone()));
            }
        }
        let raw_cookie_header = if !source_id.is_empty() {
            self.db.get_source_cookie(source_id, url)
        } else {
            String::new()
        };
        // w_tsfp/waftest are fingerprint-bound WAF tokens minted inside a specific
        // browser fingerprint; transplanting them to reqwest/cloak triggers instant WAF 403.
        let cookie_header = strip_waf_cookies(&raw_cookie_header);
        let mut payload_obj = Map::new();
        payload_obj.insert("url".into(), Value::String(url.to_string()));
        payload_obj.insert("sourceId".into(), Value::String(source_id.to_string()));
        payload_obj.insert("cookieEpoch".into(), Value::from(self.page_cache.source_epoch(source_id)));
        // cookieHeader is set per-attempt inside the retry loop below
        payload_obj.insert("headers".into(), Value::Object(hdr_map));
        payload_obj.insert("timeoutMs".into(), Value::from(28000));

        if !source_id.is_empty() {
            self.webview_sources.insert(source_id.to_string());
        }
        let use_worker = parts.iter().any(|p| p.ends_with("cloak-worker.mjs"));
        let mut attempt_cookie = cookie_header.clone();
        let v: Value = loop {
            payload_obj.insert("cookieHeader".into(), Value::String(attempt_cookie.clone()));
            // Anonymous retry must use a FRESH worker BrowserContext: reusing the
            // logged-in context would silently keep its cookies and re-trigger WAF.
            let effective_source_id = if attempt_cookie.is_empty() && !cookie_header.is_empty() {
                format!("{source_id}#anon")
            } else {
                source_id.to_string()
            };
            payload_obj.insert("sourceId".into(), Value::String(effective_source_id));
            let attempt_v: Value = if use_worker {
            self.webview_worker
                .call_worker(&parts, &payload_obj, interactive)
                .await
                .map_err(RuleExecutionError)?
        } else {
            use tokio::io::AsyncWriteExt;
            let payload = Value::Object(payload_obj.clone()).to_string();
            let mut child = tokio::process::Command::new(&parts[0])
                .args(&parts[1..])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|e| RuleExecutionError(format!("启动 WebView 助手失败: {e}")))?;
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(payload.as_bytes()).await;
                let _ = stdin.shutdown().await;
            }
            let out = tokio::time::timeout(Duration::from_secs(40), child.wait_with_output())
                .await
                .map_err(|_| RuleExecutionError("WebView 抓取超时".into()))?
                .map_err(|e| RuleExecutionError(format!("WebView 抓取失败: {e}")))?;
            if !out.status.success() {
                let err_s = String::from_utf8_lossy(&out.stderr);
                return Err(RuleExecutionError(format!("WebView 返回错误: {}", err_s.trim())));
            }
            serde_json::from_slice(&out.stdout)
                .map_err(|e| RuleExecutionError(format!("WebView 返回非 JSON: {e}")))?
            };
            let attempt_html = attempt_v.get("html").and_then(Value::as_str).unwrap_or("");
            if looks_like_waf_body(attempt_html) && !attempt_cookie.is_empty() {
                // Transplanted login cookies triggered WAF block for this fingerprint/IP: retry anonymously
                attempt_cookie = String::new();
                continue;
            }
            break attempt_v;
        };

        if !source_id.is_empty() {
            if let Some(arr) = v.get("cookies").and_then(Value::as_array) {
                let mut by_dom: std::collections::BTreeMap<String, Vec<String>> = std::collections::BTreeMap::new();
                for ck in arr {
                    let name = ck.get("name").and_then(Value::as_str).unwrap_or("").trim();
                    let val = ck.get("value").and_then(Value::as_str).unwrap_or("");
                    let dom = ck.get("domain").and_then(Value::as_str).unwrap_or("").trim().trim_start_matches('.');
                    if name.is_empty() || matches!(name, "x-waf-captcha-referer" | "w_tsfp" | "waftest") {
                        continue;
                    }
                    let target_dom = if dom.is_empty() { url } else { dom };
                    by_dom.entry(target_dom.to_string()).or_default().push(format!("{name}={val}"));
                }
                for (dom, pairs) in by_dom {
                    let target_u = if dom.starts_with("http") { dom } else { format!("https://{dom}/") };
                    let _ = self.db.set_source_cookie(source_id, &target_u, &pairs.join("; "));
                }
            }
        }
        let html = v.get("html").and_then(Value::as_str).unwrap_or("").to_string();
        if looks_like_waf_body(&html) {
            return Err(RuleExecutionError(
                "上游触发反爬/人机验证，页面未能通过校验".into(),
            ));
        }
        if html.is_empty() || !v.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            return Err(RuleExecutionError(
                v.get("error").and_then(Value::as_str).unwrap_or("WebView 返回空页面").to_string(),
            ));
        }
        Ok(html)
    }

    fn build_exec_context(&self, src_obj: &Map<String, Value>, source_key: &str, book: Option<BookContext>) -> JsExecutionContext {
        let mut js_lib = src_obj
            .get("jsLib")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(login_url) = src_obj.get("loginUrl").and_then(Value::as_str).map(str::trim) {
            if !login_url.is_empty()
                && !login_url.to_ascii_lowercase().starts_with("http://")
                && !login_url.to_ascii_lowercase().starts_with("https://")
            {
                if !js_lib.is_empty() {
                    js_lib.push('\n');
                }
                js_lib.push_str(crate::js_sandbox::strip_js_prefix(login_url));
            }
        }
        JsExecutionContext {
            source_id: source_key.to_string(),
            source_name: src_obj.get("bookSourceName").and_then(Value::as_str).unwrap_or(source_key).to_string(),
            source_comment: src_obj.get("bookSourceComment").and_then(Value::as_str).unwrap_or("").to_string(),
            js_lib,
            book: book.unwrap_or_default(),
            ..Default::default()
        }
    }

    pub fn select_list_nodes(
        &self,
        body: &str,
        list_rule: &str,
        sandbox: &JsSandbox,
        exec_ctx: &mut JsExecutionContext,
        base_url: &str,
    ) -> Vec<NodeValue> {
        let rule = list_rule.trim();
        if rule.is_empty() {
            return Vec::new();
        }
        let or_parts = split_rule_outside_js(rule, "||");
        if or_parts.len() > 1 {
            for part in or_parts {
                let res = self.select_list_nodes(body, &part, sandbox, exec_ctx, base_url);
                if !res.is_empty() {
                    return res;
                }
            }
            return Vec::new();
        }
        let and_parts = split_rule_outside_js(rule, "&&");
        if and_parts.len() > 1 {
            let mut out = Vec::new();
            for part in and_parts {
                out.extend(self.select_list_nodes(body, &part, sandbox, exec_ctx, base_url));
            }
            return out;
        }
        if is_js_rule(rule) {
            let doc = NodeValue::document(body);
            if let Some(out) = doc.eval_rule(rule, sandbox, exec_ctx, Some(body), base_url) {
                if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(out.trim()) {
                    return arr.into_iter().map(NodeValue::from_json_value).collect();
                }
            }
            return Vec::new();
        }
        // Handle <preRule><js>...</js> or <preRule>@js:... (like Qidian ruleToc: @css:...\n@js:...)
        if let Some(js_start) = rule.find("<js>") {
            if let Some(js_end_rel) = rule[js_start + 4..].find("</js>") {
                let pre = rule[..js_start].trim();
                let code = rule[js_start + 4..js_start + 4 + js_end_rel].trim();
                let pre_nodes = if pre.is_empty() {
                    Vec::new()
                } else {
                    self.select_list_nodes(body, pre, sandbox, exec_ctx, base_url)
                };
                let elem_htmls: Vec<Value> = pre_nodes
                    .iter()
                    .filter_map(|n| n.html.clone().or_else(|| n.raw_text.clone()))
                    .map(Value::String)
                    .collect();
                let mut b = Map::new();
                if !elem_htmls.is_empty() {
                    b.insert("__legado_elements".into(), Value::Array(elem_htmls));
                } else {
                    b.insert("result".into(), Value::String(body.to_string()));
                }
                b.insert("src".into(), Value::String(body.to_string()));
                b.insert("baseUrl".into(), Value::String(base_url.to_string()));
                if let Some(out) = sandbox.eval(code, &b, exec_ctx) {
                    if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(out.trim()) {
                        return arr.into_iter().map(NodeValue::from_json_value).collect();
                    }
                }
                return Vec::new();
            }
        }
        if let Some((pre, code)) = find_postfix_js(rule) {
            let pre_nodes = self.select_list_nodes(body, &pre, sandbox, exec_ctx, base_url);
            let elem_htmls: Vec<Value> = pre_nodes
                .iter()
                .filter_map(|n| n.html.clone().or_else(|| n.raw_text.clone()))
                .map(Value::String)
                .collect();
            let mut b = Map::new();
            b.insert("__legado_elements".into(), Value::Array(elem_htmls));
            b.insert("src".into(), Value::String(body.to_string()));
            b.insert("baseUrl".into(), Value::String(base_url.to_string()));
            if let Some(out) = sandbox.eval(&code, &b, exec_ctx) {
                if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(out.trim()) {
                    return arr.into_iter().map(NodeValue::from_json_value).collect();
                }
            }
            return Vec::new();
        }
        let trimmed_body = body.trim();
        let is_json = trimmed_body.starts_with('{') || trimmed_body.starts_with('[');
        if rule.starts_with('$') || (is_json && looks_like_json_path(rule)) {
            if let Ok(root) = serde_json::from_str::<Value>(trimmed_body) {
                let norm = normalize_json_path(rule);
                if let Ok(jp) = JsonPath::parse(&norm) {
                    let mut out = Vec::new();
                    for node in jp.query(&root).all() {
                        match node {
                            Value::Array(arr) => {
                                for item in arr {
                                    out.push(NodeValue::from_json_value(item.clone()));
                                }
                            }
                            other => out.push(NodeValue::from_json_value(other.clone())),
                        }
                    }
                    return out;
                }
            }
            return Vec::new();
        }
        let html_doc = Html::parse_document(body);
        let segs: Vec<&str> = strip_html_rule_prefix(rule)
            .split('@')
            .take_while(|s| !is_extractor_token(s.trim()) && s.trim() != "all")
            .collect();
        let els = select_legado_chain(vec![html_doc.root_element()], &segs);
        els.into_iter()
            .map(|e| NodeValue {
                html: Some(e.html()),
                json: None,
                raw_text: Some(e.html()),
            })
            .collect()
    }

    // ==================== Main Lifecycle Methods ====================

    pub async fn search(&self, source_json: &str, keyword: &str) -> Result<Vec<SearchResult>, RuleExecutionError> {
        let val: Value = serde_json::from_str(source_json).map_err(|e| RuleExecutionError(e.to_string()))?;
        let obj = val.as_object().ok_or_else(|| RuleExecutionError("书源 JSON 无效".into()))?;
        let source_key = obj.get("bookSourceUrl").and_then(Value::as_str).unwrap_or("").trim();
        let source_url = source_key.split("##").next().unwrap_or(source_key).split('#').next().unwrap_or(source_key).trim();

        if let Some(main_js) = obj.get("mainJs").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
            return self.run_main_js_search(main_js, source_key, source_json, keyword);
        }

        let raw_search_url = obj
            .get("searchUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RuleExecutionError("书源未配置 searchUrl".into()))?;

        let sandbox = self.sandbox();
        let mut exec_ctx = self.build_exec_context(obj, source_key, None);

        let effective_url_tpl = if is_js_rule(raw_search_url) {
            let mut b = Map::new();
            b.insert("key".into(), Value::String(keyword.to_string()));
            b.insert("keyword".into(), Value::String(keyword.to_string()));
            b.insert("page".into(), Value::from(1));
            b.insert("baseUrl".into(), Value::String(source_url.to_string()));
            b.insert("sourceId".into(), Value::String(source_url.to_string()));
            sandbox
                .eval(raw_search_url, &b, &mut exec_ctx)
                .ok_or_else(|| RuleExecutionError(exec_ctx.last_error.clone().unwrap_or_else(|| "searchUrl JS 执行失败".into())))?
        } else {
            raw_search_url.to_string()
        };

        let rendered = render_url(&effective_url_tpl, keyword, source_url, 1);
        let abs_url = absolutize_url(&rendered, source_url);
        let src_headers = self.parse_source_headers(Some(&val), source_key);
        let body = if let Some(dp) = data_url_payload(&abs_url) {
            dp
        } else {
            self.fetch_url(&abs_url, source_key, Some(&src_headers), Some(keyword)).await?
        };

        let Some(rule_search) = obj.get("ruleSearch").and_then(Value::as_object) else {
            return Ok(Vec::new());
        };
        self.extract_book_list(rule_search, &body, &abs_url, source_key, source_json, &sandbox, &mut exec_ctx)
    }

    pub async fn explore_categories(&self, source_json: &str) -> Result<Vec<ExploreCategory>, RuleExecutionError> {
        let val: Value = serde_json::from_str(source_json).map_err(|e| RuleExecutionError(e.to_string()))?;
        let obj = val.as_object().ok_or_else(|| RuleExecutionError("书源 JSON 无效".into()))?;
        let source_key = obj.get("bookSourceUrl").and_then(Value::as_str).unwrap_or("").trim();
        let source_url = source_key.split("##").next().unwrap_or(source_key).split('#').next().unwrap_or(source_key).trim();

        let raw_explore = obj
            .get("exploreUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if raw_explore.is_empty() {
            return Ok(Vec::new());
        }
        let sandbox = self.sandbox();
        let mut exec_ctx = self.build_exec_context(obj, source_key, None);
        let text = if is_js_rule(raw_explore) {
            let mut b = Map::new();
            b.insert("baseUrl".into(), Value::String(source_url.to_string()));
            b.insert("sourceId".into(), Value::String(source_url.to_string()));
            sandbox.eval(raw_explore, &b, &mut exec_ctx).unwrap_or_default()
        } else {
            raw_explore.to_string()
        };

        let trimmed = text.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(trimmed) {
                return Ok(parse_explore_json_array(&arr));
            }
        }
        Ok(parse_explore_lines(trimmed))
    }

    pub async fn explore_books(
        &self,
        source_json: &str,
        explore_url: &str,
        page: i32,
    ) -> Result<Vec<SearchResult>, RuleExecutionError> {
        let val: Value = serde_json::from_str(source_json).map_err(|e| RuleExecutionError(e.to_string()))?;
        let obj = val.as_object().ok_or_else(|| RuleExecutionError("书源 JSON 无效".into()))?;
        let source_key = obj.get("bookSourceUrl").and_then(Value::as_str).unwrap_or("").trim();
        let source_url = source_key.split("##").next().unwrap_or(source_key).split('#').next().unwrap_or(source_key).trim();

        let sandbox = self.sandbox();
        let mut exec_ctx = self.build_exec_context(obj, source_key, None);
        let url_tpl = if is_js_rule(explore_url) {
            let mut b = Map::new();
            b.insert("page".into(), Value::from(page));
            b.insert("baseUrl".into(), Value::String(source_url.to_string()));
            b.insert("sourceId".into(), Value::String(source_url.to_string()));
            sandbox.eval(explore_url, &b, &mut exec_ctx).unwrap_or_default()
        } else {
            explore_url.to_string()
        };
        let rendered = render_url(&url_tpl, "", source_url, page);
        let abs_url = absolutize_url(&rendered, source_url);
        let src_headers = self.parse_source_headers(Some(&val), source_key);
        let body = if let Some(dp) = data_url_payload(&abs_url) {
            dp
        } else {
            self.fetch_url(&abs_url, source_key, Some(&src_headers), None).await?
        };
        let rule_obj = obj
            .get("ruleExplore")
            .and_then(Value::as_object)
            .filter(|m| m.get("bookList").and_then(Value::as_str).map(|s| !s.trim().is_empty()).unwrap_or(false))
            .or_else(|| obj.get("ruleSearch").and_then(Value::as_object));
        let Some(rule) = rule_obj else { return Ok(Vec::new()); };
        self.extract_book_list(rule, &body, &abs_url, source_key, source_json, &sandbox, &mut exec_ctx)
    }

    fn extract_book_list(
        &self,
        rule: &Map<String, Value>,
        body: &str,
        base_url: &str,
        source_key: &str,
        source_json: &str,
        sandbox: &JsSandbox,
        exec_ctx: &mut JsExecutionContext,
    ) -> Result<Vec<SearchResult>, RuleExecutionError> {
        let list_rule = rule.get("bookList").and_then(Value::as_str).unwrap_or("");
        let nodes = self.select_list_nodes(body, list_rule, sandbox, exec_ctx, base_url);
        let mut out = Vec::new();
        for node in nodes {
            let name = rule
                .get("name")
                .and_then(Value::as_str)
                .and_then(|r| node.eval_rule(r, sandbox, exec_ctx, Some(body), base_url))
                .map(|s| sanitize_book_name(&s))
                .unwrap_or_default();
            let raw_book_url = rule
                .get("bookUrl")
                .and_then(Value::as_str)
                .and_then(|r| node.eval_rule(r, sandbox, exec_ctx, Some(body), base_url))
                .unwrap_or_default();
            if name.is_empty() || raw_book_url.trim().is_empty() {
                continue;
            }
            let book_url = absolutize_url(&raw_book_url, base_url);
            let author = rule
                .get("author")
                .and_then(Value::as_str)
                .and_then(|r| node.eval_rule(r, sandbox, exec_ctx, Some(body), base_url))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let cover_url = rule
                .get("coverUrl")
                .and_then(Value::as_str)
                .and_then(|r| node.eval_rule(r, sandbox, exec_ctx, Some(body), base_url))
                .map(|s| absolutize_url(&s, base_url))
                .filter(|s| !s.is_empty());
            let intro = rule
                .get("intro")
                .and_then(Value::as_str)
                .and_then(|r| node.eval_rule(r, sandbox, exec_ctx, Some(body), base_url))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let book_kind = BookKind::resolve_or_none(None, Some(&book_url), Some(source_json));
            out.push(SearchResult {
                source_id: source_key.to_string(),
                name,
                author,
                book_url,
                cover_url,
                intro,
                book_kind,
            });
        }
        Ok(out)
    }

    pub async fn details(
        &self,
        source_json: &str,
        book_url: &str,
        book_ctx: Option<BookContext>,
    ) -> Result<BookDetails, RuleExecutionError> {
        let val: Value = serde_json::from_str(source_json).map_err(|e| RuleExecutionError(e.to_string()))?;
        let obj = val.as_object().ok_or_else(|| RuleExecutionError("书源 JSON 无效".into()))?;
        let source_key = obj.get("bookSourceUrl").and_then(Value::as_str).unwrap_or("").trim();

        if let Some(main_js) = obj.get("mainJs").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
            return self.run_main_js_details(main_js, source_key, source_json, book_url, book_ctx);
        }

        let sandbox = self.sandbox();
        let mut exec_ctx = self.build_exec_context(obj, source_key, book_ctx);
        let src_headers = self.parse_source_headers(Some(&val), source_key);

        let (body, base_doc) = if let Some(dp) = data_url_payload(book_url) {
            (dp.clone(), NodeValue::from_json_str(&dp))
        } else {
            let b = self.fetch_url(book_url, source_key, Some(&src_headers), None).await?;
            let d = NodeValue::document(&b);
            (b, d)
        };

        let rule_info = obj.get("ruleBookInfo").and_then(Value::as_object);
        let doc = if let Some(init_rule) = rule_info.and_then(|r| r.get("init")).and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
            if is_js_rule(init_rule) {
                base_doc
                    .eval_rule(init_rule, &sandbox, &mut exec_ctx, Some(&body), book_url)
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| NodeValue::document(&s))
                    .unwrap_or(base_doc)
            } else if let Some(j) = base_doc.json.as_ref() {
                let norm = normalize_json_path(init_rule);
                JsonPath::parse(&norm)
                    .ok()
                    .and_then(|jp| jp.query(j).all().first().cloned().cloned())
                    .map(NodeValue::from_json_value)
                    .unwrap_or(base_doc)
            } else {
                base_doc
            }
        } else {
            base_doc
        };

        let pick = |key: &str, ctx: &mut JsExecutionContext| -> Option<String> {
            rule_info
                .and_then(|r| r.get(key))
                .and_then(Value::as_str)
                .and_then(|r| doc.eval_rule(r, &sandbox, ctx, Some(&body), book_url))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };

        let name = pick("name", &mut exec_ctx)
            .map(|s| sanitize_book_name(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "未命名书籍".to_string());
        let author = pick("author", &mut exec_ctx);
        let intro = pick("intro", &mut exec_ctx);
        let cover_url = pick("coverUrl", &mut exec_ctx).map(|s| absolutize_url(&s, book_url));
        let toc_url = pick("tocUrl", &mut exec_ctx)
            .map(|s| absolutize_url(&s, book_url))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| book_url.to_string());

        exec_ctx.book.persist_if_dirty(&self.db, source_key);
        let book_kind = BookKind::resolve_or_none(
            if exec_ctx.book.book_kind.is_empty() { None } else { Some(exec_ctx.book.book_kind.as_str()) },
            Some(book_url),
            Some(source_json),
        );
        Ok(BookDetails {
            source_id: source_key.to_string(),
            name,
            author,
            intro,
            cover_url,
            toc_url,
            variables: exec_ctx.book.variables,
            book_kind,
        })
    }

    pub async fn chapters(
        &self,
        source_json: &str,
        toc_url: &str,
        book_ctx: Option<BookContext>,
    ) -> Result<Vec<Chapter>, RuleExecutionError> {
        let val: Value = serde_json::from_str(source_json).map_err(|e| RuleExecutionError(e.to_string()))?;
        let obj = val.as_object().ok_or_else(|| RuleExecutionError("书源 JSON 无效".into()))?;
        let source_key = obj.get("bookSourceUrl").and_then(Value::as_str).unwrap_or("").trim();

        if let Some(main_js) = obj.get("mainJs").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
            return self.run_main_js_chapters(main_js, source_key, toc_url, book_ctx);
        }

        let sandbox = self.sandbox();
        let mut exec_ctx = self.build_exec_context(obj, source_key, book_ctx);
        let src_headers = self.parse_source_headers(Some(&val), source_key);
        let body = if let Some(dp) = data_url_payload(toc_url) {
            dp
        } else {
            self.fetch_url(toc_url, source_key, Some(&src_headers), None).await?
        };
        let Some(rule_toc) = obj.get("ruleToc").and_then(Value::as_object) else {
            return Ok(Vec::new());
        };
        let list_rule = rule_toc.get("chapterList").and_then(Value::as_str).unwrap_or("");
        let nodes = self.select_list_nodes(&body, list_rule, &sandbox, &mut exec_ctx, toc_url);
        let mut out = Vec::new();
        for node in nodes {
            let raw_url = rule_toc
                .get("chapterUrl")
                .and_then(Value::as_str)
                .and_then(|r| node.eval_rule(r, &sandbox, &mut exec_ctx, Some(&body), toc_url))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let Some(u) = raw_url else { continue; };
            let idx = out.len() as i32;
            let title = rule_toc
                .get("chapterName")
                .and_then(Value::as_str)
                .and_then(|r| node.eval_rule(r, &sandbox, &mut exec_ctx, Some(&body), toc_url))
                .map(|s| clean_chapter_title(s.trim()))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("第 {} 章", idx + 1));
            out.push(Chapter {
                index: idx,
                title,
                url: absolutize_url(&u, toc_url),
            });
        }
        exec_ctx.book.persist_if_dirty(&self.db, source_key);
        Ok(out)
    }

    async fn eval_raw_content_rule(
        &self,
        source_json: &str,
        chapter_url: &str,
        book_ctx: Option<BookContext>,
    ) -> Result<(String, Option<String>, String, Map<String, Value>, JsSandbox, JsExecutionContext), RuleExecutionError> {
        let val: Value = serde_json::from_str(source_json).map_err(|e| RuleExecutionError(e.to_string()))?;
        let obj = val.as_object().ok_or_else(|| RuleExecutionError("书源 JSON 无效".into()))?.clone();
        let source_key = obj.get("bookSourceUrl").and_then(Value::as_str).unwrap_or("").trim().to_string();

        let sandbox = self.sandbox();
        let mut exec_ctx = self.build_exec_context(&obj, &source_key, book_ctx);
        exec_ctx.chapter_url = chapter_url.to_string();
        let src_headers = self.parse_source_headers(Some(&val), &source_key);

        let (body, doc) = if let Some(dp) = data_url_payload(chapter_url) {
            (dp.clone(), NodeValue::from_json_str(&dp))
        } else {
            let b = self.fetch_url(chapter_url, &source_key, Some(&src_headers), None).await?;
            let d = NodeValue::document(&b);
            (b, d)
        };

        let rule_content = obj.get("ruleContent").and_then(Value::as_object);
        let content_rule = rule_content
            .and_then(|r| r.get("content"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let raw = doc
            .eval_rule(content_rule, &sandbox, &mut exec_ctx, Some(&body), chapter_url)
            .unwrap_or_default();
        let title = rule_content
            .and_then(|r| r.get("title"))
            .and_then(Value::as_str)
            .and_then(|r| doc.eval_rule(r, &sandbox, &mut exec_ctx, Some(&body), chapter_url))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        exec_ctx.book.persist_if_dirty(&self.db, &source_key);
        Ok((raw, title, body, obj, sandbox, exec_ctx))
    }

    pub async fn content(
        &self,
        source_json: &str,
        chapter_url: &str,
        book_name: Option<&str>,
        book_ctx: Option<BookContext>,
    ) -> Result<ChapterContent, RuleExecutionError> {
        let val: Value = serde_json::from_str(source_json).map_err(|e| RuleExecutionError(e.to_string()))?;
        let obj = val.as_object().ok_or_else(|| RuleExecutionError("书源 JSON 无效".into()))?;
        let source_key = obj.get("bookSourceUrl").and_then(Value::as_str).unwrap_or("").trim();
        let source_name = obj.get("bookSourceName").and_then(Value::as_str);

        if let Some(main_js) = obj.get("mainJs").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
            let raw = self.run_main_js_content(main_js, source_key, chapter_url, book_ctx)?;
            let cleaned = clean_content(&raw, Some(chapter_url));
            if crate::content_processor::is_locked_preview_content(&cleaned) {
                return Err(RuleExecutionError(format!(
                    "{}该章节仅返回试读/登录墙内容（登录态可能已失效或未订阅），请重新登录书源后重试",
                    crate::content_processor::LOCKED_PREVIEW_ERR_PREFIX
                )));
            }
            return Ok(ChapterContent {
                title: None,
                content: cleaned.clone(),
                raw_title: None,
                raw_content: Some(cleaned),
            });
        }

        let (mut raw_extracted, raw_title, body, src_obj, sandbox, mut exec_ctx) =
            self.eval_raw_content_rule(source_json, chapter_url, book_ctx).await?;

        // Qidian now renders chapters via Fock WASM with the SSR payload encrypted.
        // If the content rule produced nothing usable, decrypt the embedded payload.
        let extracted_len = clean_content(&raw_extracted, Some(chapter_url)).chars().count();
        if extracted_len < 600 && body.contains("vite-plugin-ssr_pageContext") && body.contains("\"fkp\"") {
            let cookie_hdr = self.db.get_source_cookie(source_key, chapter_url);
            match crate::qidian_fock::decrypt_chapter(&self.client, &body, &cookie_hdr).await {
                Ok(Some(plain)) => {
                    let plain_len = clean_content(&plain, Some(chapter_url)).chars().count();
                    if plain_len > extracted_len {
                        raw_extracted = plain;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    if raw_extracted.trim().is_empty() {
                        exec_ctx.last_error = Some(format!("起点正文解密失败: {e}"));
                    }
                }
            }
        }

        let mut text = clean_content(&raw_extracted, Some(chapter_url));

        // Short-text <p> heuristic
        if text.chars().count() < 500 {
            let mut paras = Vec::new();
            for caps in SHORT_P_RE.captures_iter(&body) {
                let p = clean_content(&caps[1], Some(chapter_url));
                if p.chars().count() > 2
                    && !p.contains("按←键返回")
                    && !p.contains("加入书签")
                    && !p.contains("仅放置最近浏览")
                {
                    paras.push(p);
                }
            }
            if paras.len() >= 5 {
                let joined = paras.join("\n\n");
                if joined.chars().count() > text.chars().count() {
                    text = joined;
                }
            }
        }

        // Source-level ruleContent.replaceRegex
        if let Some(rep_re) = src_obj
            .get("ruleContent")
            .and_then(|v| v.get("replaceRegex"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            for pat in REPLACE_SPLIT_RE.split(rep_re).map(str::trim).filter(|s| !s.is_empty()) {
                if let Ok(re) = Regex::new(pat) {
                    text = re.replace_all(&text, "").into_owned();
                } else if let Ok(re) = fancy_regex::Regex::new(pat) {
                    text = re.replace_all(&text, "").into_owned();
                }
            }
        }

        if crate::content_processor::is_locked_preview_content(&text) {
            return Err(RuleExecutionError(format!(
                "{}该章节仅返回试读/登录墙内容（登录态可能已失效或未订阅），请重新登录书源后重试",
                crate::content_processor::LOCKED_PREVIEW_ERR_PREFIX
            )));
        }

        if text.trim().is_empty() {
            let extra = exec_ctx
                .last_error
                .or_else(|| sandbox.last_error())
                .map(|e| format!(" ({e})"))
                .unwrap_or_default();
            return Err(RuleExecutionError(format!("未能解析到章节正文{extra}")));
        }

        // Global ReplaceRules
        let all_rules = self.db.get_enabled_replace_rules().unwrap_or_default();
        let scoped = content_processor::filter_rules_for_scope(&all_rules, book_name, Some(source_key), source_name);
        let raw_content_out = text.clone();
        let (cleaned_content, _) = if scoped.is_empty() {
            (text, vec![])
        } else {
            let mut eval_fn = |js: &str, m: &str, bn: Option<&str>, ct: Option<&str>| -> Option<String> {
                let mut b = Map::new();
                b.insert("result".into(), Value::String(m.to_string()));
                b.insert("bookName".into(), Value::String(bn.unwrap_or("").to_string()));
                b.insert("title".into(), Value::String(ct.unwrap_or("").to_string()));
                sandbox.eval(js, &b, &mut exec_ctx)
            };
            content_processor::process_content(&raw_content_out, &scoped, book_name, raw_title.as_deref(), Some(&mut eval_fn))
        };
        let cleaned_title = raw_title.as_deref().map(|t| {
            if scoped.is_empty() {
                t.to_string()
            } else {
                let mut eval_fn = |js: &str, m: &str, bn: Option<&str>, ct: Option<&str>| -> Option<String> {
                    let mut b = Map::new();
                    b.insert("result".into(), Value::String(m.to_string()));
                    b.insert("bookName".into(), Value::String(bn.unwrap_or("").to_string()));
                    b.insert("title".into(), Value::String(ct.unwrap_or("").to_string()));
                    sandbox.eval(js, &b, &mut exec_ctx)
                };
                content_processor::process_title(t, &scoped, book_name, Some(&mut eval_fn)).0
            }
        });

        Ok(ChapterContent {
            title: cleaned_title,
            content: cleaned_content,
            raw_title,
            raw_content: Some(raw_content_out),
        })
    }

    pub async fn manga_images(
        &self,
        source_json: &str,
        chapter_url: &str,
        book_ctx: Option<BookContext>,
    ) -> Result<Vec<String>, RuleExecutionError> {
        let (raw, _, _, _, _, _) = self.eval_raw_content_rule(source_json, chapter_url, book_ctx).await?;
        Ok(split_image_urls(&raw, chapter_url))
    }

    pub async fn audio_tracks(
        &self,
        source_json: &str,
        chapter_url: &str,
        book_ctx: Option<BookContext>,
    ) -> Result<Vec<AudioTrackSpec>, RuleExecutionError> {
        let (raw, _, _, _, _, _) = self.eval_raw_content_rule(source_json, chapter_url, book_ctx).await?;
        Ok(split_audio_tracks(&raw, chapter_url))
    }

    // ==================== Login UI / Actions / Check ====================

    pub fn parse_login_ui(&self, source_json: &str, source_key: &str) -> (Vec<SourceLoginUiItem>, Option<String>) {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(source_json) else {
            return (Vec::new(), None);
        };
        let login_url = obj
            .get("loginUrl")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let http_login_url = login_url
            .as_deref()
            .filter(|u| u.to_ascii_lowercase().starts_with("http://") || u.to_ascii_lowercase().starts_with("https://"))
            .map(String::from);

        let raw_ui = match obj.get("loginUi") {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(Value::Array(arr)) => serde_json::to_string(arr).unwrap_or_default(),
            _ => String::new(),
        };

        if raw_ui.is_empty() {
            if let Some(u) = &http_login_url {
                return (
                    vec![SourceLoginUiItem {
                        name: "打开登录网页".into(),
                        item_type: "button".into(),
                        action: Some(u.clone()),
                        chars: None,
                        default: None,
                        view_name: None,
                        style: None,
                        key: None,
                        hint: None,
                        value: None,
                        options: None,
                        countdown: None,
                    }],
                    http_login_url,
                );
            }
            return (Vec::new(), http_login_url);
        }

        let effective_json = if is_js_rule(&raw_ui) {
            let sb = self.sandbox();
            let mut ctx = self.build_exec_context(&obj, source_key, None);
            sb.eval(&raw_ui, &Map::new(), &mut ctx).unwrap_or_default()
        } else {
            raw_ui
        };
        let items: Vec<SourceLoginUiItem> = serde_json::from_str(&effective_json).unwrap_or_default();
        (items, http_login_url)
    }

    pub fn execute_login_action(
        &self,
        source_json: &str,
        source_key: &str,
        action: &str,
        login_data: HashMap<String, String>,
        is_long_click: bool,
    ) -> SourceLoginActionResult {
        let trimmed = action.trim();
        if trimmed.to_ascii_lowercase().starts_with("http://") || trimmed.to_ascii_lowercase().starts_with("https://") {
            return SourceLoginActionResult {
                success: true,
                toast_messages: vec![],
                open_url: Some(trimmed.to_string()),
                copy_text: None,
                updated_login_info: None,
                updated_login_header: None,
                updated_variable: None,
                re_render_ui: false,
                error: None,
            };
        }
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(source_json) else {
            return SourceLoginActionResult {
                success: false,
                toast_messages: vec![],
                open_url: None,
                copy_text: None,
                updated_login_info: None,
                updated_login_header: None,
                updated_variable: None,
                re_render_ui: false,
                error: Some("书源 JSON 无效".into()),
            };
        };

        let sb = self.sandbox();
        let mut ctx = self.build_exec_context(&obj, source_key, None);
        ctx.initial_login_info = login_data.clone();

        let http_login_url = obj
            .get("loginUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| u.to_ascii_lowercase().starts_with("http://") || u.to_ascii_lowercase().starts_with("https://"))
            .map(String::from);

        let is_default_login_call = trimmed.eq_ignore_ascii_case("login") || trimmed.starts_with("login(");
        let script = if is_default_login_call {
            if http_login_url.is_some() {
                format!(
                    "if (typeof login === 'function') {{ login.apply(this); }} else {{ '__LEGADO_NO_LOGIN_FN__'; }}"
                )
            } else {
                format!("if (typeof login === 'function') {{ login.apply(this); }} else {{ {trimmed}; }}")
            }
        } else {
            trimmed.to_string()
        };

        let mut bindings = Map::new();
        bindings.insert("result".into(), serde_json::to_value(&login_data).unwrap_or(Value::Object(Map::new())));
        bindings.insert("baseUrl".into(), Value::String(source_key.to_string()));
        bindings.insert("sourceId".into(), Value::String(source_key.to_string()));
        bindings.insert("bookSourceUrl".into(), Value::String(source_key.to_string()));
        bindings.insert("isLongClick".into(), Value::Bool(is_long_click));

        let eval_res = sb.eval(&script, &bindings, &mut ctx);
        if eval_res.as_deref().map(str::trim) == Some("__LEGADO_NO_LOGIN_FN__") {
            if let Some(u) = http_login_url {
                ctx.open_url = Some(u);
                ctx.toast_messages.push("该书源未内置登录脚本，已为你打开登录网页".into());
            }
        }
        let is_inline_open = ctx
            .open_url
            .as_deref()
            .map(|u| u.starts_with("data:"))
            .unwrap_or(false);
        let mut toasts = ctx.toast_messages;
        if is_inline_open {
            for t in &mut toasts {
                if t.contains("未读取到设置结果") {
                    *t = "设置中心已在内置浏览器中打开，改动会自动保存".to_string();
                }
            }
        }
        let latest = self.db.get_source_login_state(source_key).ok();
        SourceLoginActionResult {
            success: ctx.last_error.is_none(),
            toast_messages: toasts,
            open_url: ctx.open_url,
            copy_text: ctx.copy_text,
            updated_login_info: latest.as_ref().map(|s| s.login_info.clone()),
            updated_login_header: latest.as_ref().and_then(|s| s.login_header.clone()),
            updated_variable: latest.as_ref().and_then(|s| s.source_variable.clone()),
            re_render_ui: ctx.re_render_ui,
            error: ctx.last_error,
        }
    }

    pub fn check_login_status(&self, source_json: &str, source_key: &str) -> SourceLoginCheckResult {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(source_json) else {
            return SourceLoginCheckResult { logged_in: false, message: Some("书源 JSON 无效".into()), cookie_count: 0, login_updated_at: None, login_expired: Some(false) };
        };
        let check_js = obj.get("loginCheckJs").and_then(Value::as_str).map(str::trim).unwrap_or("");
        if check_js.is_empty() {
            let (logged_in, login_updated_at, cookie_count) = self.db.get_source_login_status(source_key);
            let expired = self.db.get_source_login_expired(source_key);
            return SourceLoginCheckResult {
                logged_in,
                message: None,
                cookie_count,
                login_updated_at,
                login_expired: Some(expired),
            };
        }
        let sb = self.sandbox();
        let mut ctx = self.build_exec_context(&obj, source_key, None);
        let mut b = Map::new();
        b.insert("baseUrl".into(), Value::String(source_key.to_string()));
        b.insert("sourceId".into(), Value::String(source_key.to_string()));
        let res = sb.eval(check_js, &b, &mut ctx).unwrap_or_default();
        let t = res.trim();
        let ok = t.eq_ignore_ascii_case("true")
            || (!t.is_empty() && !t.eq_ignore_ascii_case("false") && t != "0" && !t.contains("未登录"));
        let (stored_logged_in, login_updated_at, cookie_count) = self.db.get_source_login_status(source_key);
        let expired = !ok && stored_logged_in;
        if stored_logged_in || ok {
            let _ = self.db.set_source_login_expired(source_key, expired);
        }
        SourceLoginCheckResult {
            logged_in: ok,
            message: if t.is_empty() { ctx.last_error } else { Some(t.to_string()) },
            cookie_count,
            login_updated_at,
            login_expired: Some(expired),
        }
    }

    // ==================== mainJs Runner ====================

    fn run_main_js_search(
        &self,
        main_js: &str,
        source_key: &str,
        source_json: &str,
        keyword: &str,
    ) -> Result<Vec<SearchResult>, RuleExecutionError> {
        let sb = self.sandbox();
        let mut ctx = JsExecutionContext {
            source_id: source_key.to_string(),
            js_lib: main_js.to_string(),
            ..Default::default()
        };
        let mut b = Map::new();
        b.insert("keyword".into(), Value::String(keyword.to_string()));
        let out = sb
            .eval("JSON.stringify(search(keyword, 1) || [])", &b, &mut ctx)
            .ok_or_else(|| RuleExecutionError(ctx.last_error.unwrap_or_else(|| "mainJs search 失败".into())))?;
        let arr: Vec<Value> = serde_json::from_str(&out).unwrap_or_default();
        let mut res = Vec::new();
        for item in arr {
            let Some(m) = item.as_object() else { continue; };
            let name = m.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let book_url = m.get("bookUrl").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if name.is_empty() || book_url.is_empty() { continue; }
            res.push(SearchResult {
                source_id: source_key.to_string(),
                name,
                author: m.get("author").and_then(Value::as_str).map(String::from),
                book_url: book_url.clone(),
                cover_url: m.get("coverUrl").and_then(Value::as_str).map(String::from),
                intro: m.get("intro").and_then(Value::as_str).map(String::from),
                book_kind: BookKind::resolve_or_none(None, Some(&book_url), Some(source_json)),
            });
        }
        Ok(res)
    }

    fn run_main_js_details(
        &self,
        main_js: &str,
        source_key: &str,
        source_json: &str,
        book_url: &str,
        book_ctx: Option<BookContext>,
    ) -> Result<BookDetails, RuleExecutionError> {
        let sb = self.sandbox();
        let mut ctx = JsExecutionContext {
            source_id: source_key.to_string(),
            js_lib: main_js.to_string(),
            book: book_ctx.unwrap_or_else(|| BookContext { book_url: book_url.into(), toc_url: book_url.into(), ..Default::default() }),
            ..Default::default()
        };
        let out = sb
            .eval("JSON.stringify(getBookInfo(book) || {})", &Map::new(), &mut ctx)
            .ok_or_else(|| RuleExecutionError(ctx.last_error.unwrap_or_else(|| "mainJs getBookInfo 失败".into())))?;
        let m: Map<String, Value> = serde_json::from_str(&out).unwrap_or_default();
        Ok(BookDetails {
            source_id: source_key.to_string(),
            name: m.get("name").and_then(Value::as_str).unwrap_or("未命名书籍").to_string(),
            author: m.get("author").and_then(Value::as_str).map(String::from),
            intro: m.get("intro").and_then(Value::as_str).map(String::from),
            cover_url: m.get("coverUrl").and_then(Value::as_str).map(String::from),
            toc_url: m.get("tocUrl").and_then(Value::as_str).unwrap_or(book_url).to_string(),
            variables: ctx.book.variables,
            book_kind: BookKind::resolve_or_none(None, Some(book_url), Some(source_json)),
        })
    }

    fn run_main_js_chapters(
        &self,
        main_js: &str,
        source_key: &str,
        toc_url: &str,
        book_ctx: Option<BookContext>,
    ) -> Result<Vec<Chapter>, RuleExecutionError> {
        let sb = self.sandbox();
        let mut ctx = JsExecutionContext {
            source_id: source_key.to_string(),
            js_lib: main_js.to_string(),
            book: book_ctx.unwrap_or_else(|| BookContext { book_url: toc_url.into(), toc_url: toc_url.into(), ..Default::default() }),
            ..Default::default()
        };
        let out = sb
            .eval("JSON.stringify(getChapters(book) || [])", &Map::new(), &mut ctx)
            .ok_or_else(|| RuleExecutionError(ctx.last_error.unwrap_or_else(|| "mainJs getChapters 失败".into())))?;
        let arr: Vec<Value> = serde_json::from_str(&out).unwrap_or_default();
        let mut out_chs = Vec::new();
        for item in arr {
            let Some(m) = item.as_object() else { continue; };
            let Some(url) = m.get("url").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else { continue; };
            let idx = out_chs.len() as i32;
            let title = m.get("title").and_then(Value::as_str).unwrap_or("").trim();
            out_chs.push(Chapter {
                index: idx,
                title: if clean_chapter_title(&title).is_empty() { format!("第 {} 章", idx + 1) } else { clean_chapter_title(&title) },
                url: url.to_string(),
            });
        }
        Ok(out_chs)
    }

    fn run_main_js_content(
        &self,
        main_js: &str,
        source_key: &str,
        chapter_url: &str,
        book_ctx: Option<BookContext>,
    ) -> Result<String, RuleExecutionError> {
        let sb = self.sandbox();
        let mut ctx = JsExecutionContext {
            source_id: source_key.to_string(),
            js_lib: main_js.to_string(),
            book: book_ctx.unwrap_or_default(),
            chapter_url: chapter_url.to_string(),
            ..Default::default()
        };
        sb.eval("getContent(chapter, book, null)", &Map::new(), &mut ctx)
            .ok_or_else(|| RuleExecutionError(ctx.last_error.unwrap_or_else(|| "mainJs getContent 失败".into())))
    }
}

pub fn split_image_urls(raw: &str, base_url: &str) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    let trimmed = raw.trim();
    if trimmed.contains("<img") || trimmed.contains("<IMG") {
        let doc = Html::parse_fragment(trimmed);
        let sel = Selector::parse("img").unwrap();
        for img in doc.select(&sel) {
            if let Some(u) = ["data-src", "data-original", "src"]
                .iter()
                .find_map(|a| img.value().attr(a).map(str::trim).filter(|s| !s.is_empty()))
            {
                candidates.push(u.to_string());
            }
        }
    }
    if candidates.is_empty() && trimmed.starts_with('[') {
        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(trimmed) {
            for v in arr {
                if let Some(s) = v.as_str() {
                    candidates.push(s.to_string());
                }
            }
        }
    }
    if candidates.is_empty() {
        for line in trimmed.lines() {
            let l = line.trim();
            if !l.is_empty() {
                candidates.push(l.to_string());
            }
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for c in candidates {
        let cleaned = c
            .split(",{")
            .next()
            .unwrap_or(&c)
            .split(",%7B")
            .next()
            .unwrap_or(&c)
            .split(",%7b")
            .next()
            .unwrap_or(&c)
            .trim()
            .trim_end_matches(',')
            .trim();
        if cleaned.is_empty() {
            continue;
        }
        let abs = absolutize_url(cleaned, base_url);
        if (abs.starts_with("http://") || abs.starts_with("https://")) && seen.insert(abs.clone()) {
            out.push(abs);
        }
    }
    out
}

pub fn split_audio_tracks(raw: &str, base_url: &str) -> Vec<AudioTrackSpec> {
    let trimmed = raw.trim();
    let mut raw_items: Vec<String> = Vec::new();
    if trimmed.starts_with('[') {
        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(trimmed) {
            for v in arr {
                match v {
                    Value::String(s) => raw_items.push(s),
                    Value::Object(_) => {
                        if let Ok(s) = serde_json::to_string(&v) {
                            raw_items.push(s);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if raw_items.is_empty() && (trimmed.contains("<audio") || trimmed.contains("<source")) {
        let doc = Html::parse_fragment(trimmed);
        let sel = Selector::parse("audio[src], source[src]").unwrap();
        for el in doc.select(&sel) {
            if let Some(s) = el.value().attr("src").map(str::trim).filter(|s| !s.is_empty()) {
                raw_items.push(s.to_string());
            }
        }
    }
    if raw_items.is_empty() {
        for line in trimmed.lines() {
            let l = line.trim();
            if !l.is_empty() {
                raw_items.push(l.to_string());
            }
        }
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in raw_items {
        if let Some(mut spec) = parse_audio_track_item(&item) {
            spec.url = absolutize_url(&spec.url, base_url);
            if !spec.url.starts_with("http://") && !spec.url.starts_with("https://") {
                continue;
            }
            let key = format!("{}\0{}", spec.url, spec.headers_json.as_deref().unwrap_or(""));
            if seen.insert(key) {
                out.push(spec);
            }
        }
    }
    out
}

fn parse_audio_track_item(raw: &str) -> Option<AudioTrackSpec> {
    let cleaned = raw.trim().trim_end_matches(',').trim().trim_matches('"').trim();
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.starts_with('{') {
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(cleaned) {
            let u = obj
                .get("url")
                .or_else(|| obj.get("src"))
                .and_then(Value::as_str)?
                .trim()
                .to_string();
            let headers = obj
                .get("headers")
                .and_then(|v| serde_json::to_string(v).ok());
            return Some(AudioTrackSpec { url: u, headers_json: headers });
        }
    }
    if let Some((u, opt)) = cleaned.split_once(",{") {
        let headers = serde_json::from_str::<Value>(&format!("{{{opt}"))
            .ok()
            .and_then(|v| v.get("headers").and_then(|h| serde_json::to_string(h).ok()));
        return Some(AudioTrackSpec {
            url: u.trim().to_string(),
            headers_json: headers,
        });
    }
    if let Some((u, opt_enc)) = cleaned.split_once(",%7B").or_else(|| cleaned.split_once(",%7b")) {
        let decoded = percent_encoding::percent_decode_str(&format!("%7B{opt_enc}"))
            .decode_utf8_lossy()
            .into_owned();
        let headers = serde_json::from_str::<Value>(&decoded)
            .ok()
            .and_then(|v| v.get("headers").and_then(|h| serde_json::to_string(h).ok()));
        return Some(AudioTrackSpec {
            url: u.trim().to_string(),
            headers_json: headers,
        });
    }
    Some(AudioTrackSpec {
        url: cleaned.to_string(),
        headers_json: None,
    })
}

fn parse_explore_json_array(arr: &[Value]) -> Vec<ExploreCategory> {
    let mut out = Vec::new();
    for item in arr {
        let Some(obj) = item.as_object() else { continue; };
        let title = obj
            .get("title")
            .or_else(|| obj.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if title.is_empty() {
            continue;
        }
        let mut sub = Vec::new();
        let url = match obj.get("url") {
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() { None } else { Some(t.to_string()) }
            }
            Some(Value::Array(nested)) => {
                sub = parse_explore_json_array(nested);
                None
            }
            _ => None,
        };
        if sub.is_empty() {
            for k in ["subCategories", "children", "list", "items"] {
                if let Some(Value::Array(nested)) = obj.get(k) {
                    sub = parse_explore_json_array(nested);
                    break;
                }
            }
        }
        out.push(ExploreCategory {
            title,
            url,
            sub_categories: sub,
        });
    }
    out
}

fn parse_explore_lines(text: &str) -> Vec<ExploreCategory> {
    let mut result: Vec<ExploreCategory> = Vec::new();
    let mut current_group_title: Option<String> = None;
    let mut current_items: Vec<ExploreCategory> = Vec::new();

    let flush = |title: &mut Option<String>, items: &mut Vec<ExploreCategory>, out: &mut Vec<ExploreCategory>| {
        if let Some(gt) = title.take() {
            out.push(ExploreCategory {
                title: gt,
                url: None,
                sub_categories: std::mem::take(items),
            });
        } else if !items.is_empty() {
            out.append(items);
        }
    };

    for raw_line in text.lines() {
        for chunk in raw_line.split("&&") {
            let line = chunk.trim();
            if line.is_empty() {
                continue;
            }
            if let Some((t, u)) = line.split_once("::") {
                let title = t.trim().to_string();
                let url = u.trim();
                let cat = ExploreCategory {
                    title,
                    url: if url.is_empty() { None } else { Some(url.to_string()) },
                    sub_categories: vec![],
                };
                if current_group_title.is_some() {
                    current_items.push(cat);
                } else {
                    result.push(cat);
                }
            } else {
                flush(&mut current_group_title, &mut current_items, &mut result);
                current_group_title = Some(line.to_string());
            }
        }
    }
    flush(&mut current_group_title, &mut current_items, &mut result);
    result
}

fn extract_charset_from_ct(ct: &str) -> Option<String> {
    for part in ct.split(';').skip(1) {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim().eq_ignore_ascii_case("charset") {
                return Some(v.trim().trim_matches('"').to_string());
            }
        }
    }
    None
}

fn decompress_if_needed(bytes: &[u8], content_encoding: &str) -> Vec<u8> {
    let is_gzip_magic = bytes.len() >= 2 && bytes[0] == 0x1F && bytes[1] == 0x8B;
    if is_gzip_magic || content_encoding.contains("gzip") {
        let dec = GzDecoder::new(bytes);
        let mut out = Vec::new();
        if dec.take(MAX_BODY_BYTES as u64).read_to_end(&mut out).is_ok() && !out.is_empty() {
            return out;
        }
    } else if content_encoding.contains("deflate") {
        let dec = ZlibDecoder::new(bytes);
        let mut out = Vec::new();
        if dec.take(MAX_BODY_BYTES as u64).read_to_end(&mut out).is_ok() && !out.is_empty() {
            return out;
        }
    }
    bytes.to_vec()
}

fn decode_with_charset(bytes: &[u8], charset: Option<&str>) -> String {
    if let Some(cs) = charset.and_then(|c| Encoding::for_label(c.as_bytes())) {
        let (cow, _, _) = cs.decode(bytes);
        return cow.into_owned();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    let (gb, _, had_err) = encoding_rs::GB18030.decode(bytes);
    if !had_err {
        return gb.into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn encode_with_charset(text: &str, charset: Option<&str>) -> Vec<u8> {
    if let Some(cs) = charset.and_then(|c| Encoding::for_label(c.as_bytes())) {
        let (cow, _, _) = cs.encode(text);
        return cow.into_owned();
    }
    text.as_bytes().to_vec()
}

pub fn run_async_blocking<F, T>(fut: F) -> T
where
    F: std::future::Future<Output = T>,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(fut))
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("temp tokio runtime")
            .block_on(fut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_legado_url_templates_and_options() {
        let u = render_url("https://ex.com/s?q={{key}}&p={{page-1}}", "三体", "https://ex.com", 1);
        assert!(u.ends_with("&p=0"));
        assert!(u.contains("q=%E4%B8%89%E4%BD%93"));
        let (base, opts) = split_url_options(r#"https://ex.com/api,{"method":"POST","body":"k={{key}}","headers":{"X-A":"1"}}"#);
        assert_eq!(base, "https://ex.com/api");
        let o = opts.unwrap();
        assert_eq!(o.method, "POST");
        assert_eq!(o.headers, vec![("X-A".into(), "1".into())]);
    }

    #[test]
    fn evaluates_html_json_regex_and_js_rules() {
        let html = r#"<div class="list"><a href="/b/1">  《星际》 </a><span>作者A</span></div>"#;
        let doc = NodeValue::document(html);
        let sb = JsSandbox::default();
        let mut ctx = JsExecutionContext::default();
        assert_eq!(
            doc.eval_rule("class.list@tag.a.0@href", &sb, &mut ctx, Some(html), "https://ex.com").as_deref(),
            Some("/b/1")
        );
        assert_eq!(
            doc.eval_rule("class.list@tag.a.0@text##《|》##", &sb, &mut ctx, Some(html), "https://ex.com").as_deref(),
            Some("星际")
        );

        let json = r#"{"data":{"title":"Hello World","id":42}}"#;
        let jdoc = NodeValue::document(json);
        assert_eq!(
            jdoc.eval_rule("$.data.title@js:result.toUpperCase()", &sb, &mut ctx, Some(json), "https://ex.com").as_deref(),
            Some("HELLO WORLD")
        );

        // 起点正文段落内嵌本章说计数 review 子树，@text 提取必须结构性跳过，
        // 不能把计数粘到段落尾巴上（正文中合法的数字结尾不受影响）。
        let chapter_html = r#"<div class="content"><p><span class="content-text">【嗨嗨嗨！来了奥！】</span><span class="review" data-type="hot"><span class="review-icon"></span><span class="review-count">11</span></span></p><p><span class="content-text">第二段正文11451</span><span class="review"><span class="review-count">1</span></span></p></div>"#;
        let cdoc = NodeValue::document(chapter_html);
        assert_eq!(
            cdoc.eval_rule(".content@p@text", &sb, &mut ctx, Some(chapter_html), "https://www.qidian.com").as_deref(),
            Some("【嗨嗨嗨！来了奥！】\n第二段正文11451")
        );
    }

    #[test]
    fn cleans_qidian_chapter_title_decorations() {
        assert_eq!(
            clean_chapter_title("\u{1F4AE}\u{3016}第一章 你们这游戏挺逼真啊         \u{3017}\u{1F4AE}"),
            "第一章 你们这游戏挺逼真啊"
        );
        assert_eq!(
            clean_chapter_title("\u{1F48E}\u{3016}第一百三十章 贝克兰德的隐秘聚会（第一更）                                      \u{3017}\u{1F48E}"),
            "\u{1F48E}第一百三十章 贝克兰德的隐秘聚会（第一更）"
        );
        assert_eq!(clean_chapter_title("第一章 绯红"), "第一章 绯红");
        assert_eq!(clean_chapter_title(""), "");
    }

    #[test]
    fn splits_manga_images_and_audio_tracks() {
        let imgs = split_image_urls(r#"<img data-src="/1.webp"><img src="https://cdn.ex/2.jpg,{"headers":{}}">"#, "https://ex.com/ch/1");
        assert_eq!(imgs, vec!["https://ex.com/1.webp", "https://cdn.ex/2.jpg"]);

        let tracks = split_audio_tracks(r#"[{"url":"/a.mp3","headers":{"Referer":"https://ex.com"}}]"#, "https://ex.com/ch/1");
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].url, "https://ex.com/a.mp3");
        assert!(tracks[0].headers_json.as_deref().unwrap().contains("Referer"));
    }

    #[test]
    fn parses_webview_option_detects_waf_and_handles_url_only_login() {
        let (_u, opts) = split_url_options(r#"https://www.qidian.com/so/{{key}}.html,{"webView":true}"#);
        assert!(opts.unwrap().web_view);
        assert!(is_waf_challenge(202, r#"<script src="/C2WF946J0/probe.js?v=vc1jasc"></script>"#));
        assert!(is_waf_challenge(403, ""));
        assert!(is_waf_challenge(200, r#"<script>var seqid="abc__captcha"</script>"#));
        assert!(!is_waf_challenge(200, "<html><body>正常页面正文</body></html>"));

        let db = Database::open(&std::env::temp_dir().join(format!("legado_rr_login_{}.sqlite", std::process::id()))).unwrap();
        let rr = RuleRunner::new(db, vec![]);
        let src = r#"{"bookSourceName":"起点","bookSourceUrl":"https://www.qidian.com","loginUrl":"https://www.qidian.com/all/"}"#;
        let res = rr.execute_login_action(src, "https://www.qidian.com", "login(true)", HashMap::new(), false);
        assert!(res.error.is_none());
        assert!(res.success);
        assert_eq!(res.open_url.as_deref(), Some("https://www.qidian.com/all/"));
    }

    #[test]
    fn evaluates_qidian_combinators_text_selector_and_css_postfix_js() {
        let html = r#"
        <div class="book-img-text"><ul><li>
          <div class="book-mid-info">
            <h3><a href="//www.qidian.com/book/123/">测试书</a></h3>
            <p class="author"><a class="name">乌贼</a><a href="/x">玄幻</a><span>完结</span></p>
          </div>
          <div class="book-right-info"><div class="total"><p><span>446万</span>总字数</p></div></div>
        </li></ul></div>
        <div id="allCatalog">
          <div class="catalog-volume">
            <label><h3 class="volume-name">第一卷 免费</h3></label>
            <ul><li><a href="//www.qidian.com/chapter/123/1/" title="首发时间：2026-01-01 章节字数：1000">第一章</a></li></ul>
          </div>
        </div>"#;
        let sb = JsSandbox::default();
        let mut ctx = JsExecutionContext::default();
        let doc = NodeValue::document(html);
        assert_eq!(
            doc.eval_rule(".book-info-title@a@text||.book-mid-info@a.0@text", &sb, &mut ctx, Some(html), "https://www.qidian.com").as_deref(),
            Some("测试书")
        );
        assert_eq!(
            doc.eval_rule(".author@a.1@text&&.author@span@text", &sb, &mut ctx, Some(html), "https://www.qidian.com").as_deref(),
            Some("玄幻\n完结")
        );
        assert_eq!(
            doc.eval_rule("text.总字数@p@text##总字数", &sb, &mut ctx, Some(html), "https://www.qidian.com").as_deref(),
            Some("446万")
        );
        assert_eq!(
            doc.eval_rule("书:{{@@.book-mid-info@a.0@text}}", &sb, &mut ctx, Some(html), "https://www.qidian.com").as_deref(),
            Some("书:测试书")
        );

        let db = Database::open(&std::env::temp_dir().join(format!("legado_rr_qd_{}.sqlite", std::process::id()))).unwrap();
        let rr = RuleRunner::new(db, vec![]);
        let toc_rule = "@css:\n#allCatalog>.catalog-volume>label,\n#allCatalog>.catalog-volume>ul\n@js:\nlist=[];$=result;for(i in $){if(/volume-name/.test(String($[i]))){list.push({text:$[i].text(),volume:true});}else{$[i].select('li').forEach(a=>{list.push({text:a.select('a').text(),href:a.select('a').attr('href')});});}}\nlist";
        let nodes = rr.select_list_nodes(html, toc_rule, &sb, &mut ctx, "https://www.qidian.com");
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[1].eval_rule("text", &sb, &mut ctx, None, "https://www.qidian.com").as_deref(), Some("第一章"));
        assert_eq!(nodes[1].eval_rule("href", &sb, &mut ctx, None, "https://www.qidian.com").as_deref(), Some("//www.qidian.com/chapter/123/1/"));
    }
}




pub fn clean_chapter_title(raw: &str) -> String {
    let trimmed = raw.trim();
    let is_vip = trimmed.starts_with('\u{1F48E}');
    let stripped: String = trimmed
        .chars()
        .filter(|c| !matches!(c, '\u{1F4AE}' | '\u{1F48E}' | '\u{1F3EE}'))
        .collect();
    let mut s = stripped.trim().to_string();
    for (l, r) in [('\u{3016}', '\u{3017}'), ('\u{3010}', '\u{3011}'), ('\u{300E}', '\u{300F}'), ('\u{300C}', '\u{300D}')] {
        if s.starts_with(l) && s.ends_with(r) && s.len() > l.len_utf8() + r.len_utf8() {
            s = s[l.len_utf8()..s.len() - r.len_utf8()].trim().to_string();
            break;
        }
    }
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if is_vip && !collapsed.is_empty() {
        format!("\u{1F48E}{collapsed}")
    } else {
        collapsed
    }
}

pub fn looks_like_waf_body(body: &str) -> bool {
    const STRONG: &[&str] = &[
        "WAF拦截页面",
        "您的请求已中断",
        "__captcha\"",
        "TencentCaptcha('",
        "cf-browser-verification",
        "Just a moment",
    ];
    if STRONG.iter().any(|m| body.contains(m)) {
        return true;
    }
    if body.len() >= 16384 {
        return false;
    }
    const WEAK: &[&str] = &["__TENCENT_CHAOS_VM", "var buid", "/C2WF946J0/probe"];
    WEAK.iter().any(|m| body.contains(m))
}

pub fn strip_waf_cookies(cookie_header: &str) -> String {
    cookie_header
        .split(';')
        .map(|part| part.trim())
        .filter(|part| {
            let name = part.split('=').next().unwrap_or("").trim();
            !name.is_empty()
                && !matches!(name, "w_tsfp" | "waftest" | "x-waf-captcha-referer")
        })
        .map(|part| part.to_string())
        .collect::<Vec<_>>()
        .join("; ")
}

pub fn is_waf_challenge(status: u16, body: &str) -> bool {
    if body.trim().is_empty() && matches!(status, 202 | 403 | 412 | 429 | 503) {
        return true;
    }
    looks_like_waf_body(body)
}

pub fn html_unescape(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&#160;", " ")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}
