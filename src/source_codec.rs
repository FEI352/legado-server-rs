use crate::db::sources::{normalize_source_url, parse_rss_source_lenient, parse_source_lenient, ParsedRssSource, ParsedSource};
use crate::models::{ReplaceRule, ValidateResponse};
use serde_json::{Map, Value};

pub const MAX_SOURCE_BYTES: usize = 1024 * 1024;

pub fn strip_bom(s: &str) -> &str {
    s.trim().trim_start_matches('\u{feff}').trim()
}

pub fn parse_source(raw: &str, keep_group: bool) -> Result<ParsedSource, String> {
    let cleaned = strip_bom(raw);
    if cleaned.is_empty() {
        return Err("书源内容为空".into());
    }
    if cleaned.len() > MAX_SOURCE_BYTES {
        return Err("书源超出 1 MiB 大小限制".into());
    }
    let mut val: Value = serde_json::from_str(cleaned).map_err(|e| format!("JSON 格式错误: {e}"))?;
    let obj = val.as_object_mut().ok_or_else(|| "书源必须是 JSON 对象".to_string())?;
    if !obj.contains_key("bookSourceUrl") && obj.contains_key("sourceUrl") {
        return Err("该对象是订阅源而非书源".into());
    }
    let raw_url = obj
        .get("bookSourceUrl")
        .or_else(|| obj.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少 bookSourceUrl".to_string())?
        .to_string();
    let prefixed = if raw_url.starts_with("//") {
        format!("https:{raw_url}")
    } else {
        raw_url
    };
    let norm_url = normalize_source_url(&prefixed);
    let name = obj
        .get("bookSourceName")
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&norm_url)
        .to_string();
    let group = if keep_group {
        obj.get("bookSourceGroup")
            .or_else(|| obj.get("sourceGroup"))
            .or_else(|| obj.get("group"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    } else {
        obj.remove("bookSourceGroup");
        obj.remove("sourceGroup");
        obj.remove("group");
        None
    };
    let enabled = obj
        .get("enabled")
        .or_else(|| obj.get("enable"))
        .map(|v| match v {
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_i64().map(|x| x != 0).unwrap_or(true),
            Value::String(s) => !matches!(s.trim().to_ascii_lowercase().as_str(), "false" | "0"),
            _ => true,
        })
        .unwrap_or(true);
    let is_js = obj
        .get("mainJs")
        .and_then(Value::as_str)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let has_login = ["loginUi", "loginUrl", "loginCheckJs"].iter().any(|k| {
        obj.get(*k)
            .map(|v| match v {
                Value::String(s) => !s.trim().is_empty(),
                Value::Array(a) => !a.is_empty(),
                Value::Object(m) => !m.is_empty(),
                _ => false,
            })
            .unwrap_or(false)
    });

    obj.insert("bookSourceUrl".into(), Value::String(norm_url.clone()));
    obj.insert("bookSourceName".into(), Value::String(name.clone()));
    if keep_group {
        if let Some(g) = &group {
            obj.insert("bookSourceGroup".into(), Value::String(g.clone()));
        }
        obj.remove("sourceGroup");
        obj.remove("group");
    }
    let normalized = serde_json::to_string(&val).unwrap_or_else(|_| cleaned.to_string());
    Ok(ParsedSource {
        id: norm_url.clone(),
        name,
        url: norm_url,
        group,
        enabled,
        is_js,
        has_login,
        payload: normalized,
    })
}

pub fn parse_source_list(body: &str) -> Result<Vec<String>, String> {
    let cleaned = strip_bom(body);
    if cleaned.is_empty() {
        return Err("内容为空".into());
    }
    if let Ok(val) = serde_json::from_str::<Value>(cleaned) {
        match val {
            Value::Array(arr) => {
                let items: Vec<String> = arr
                    .into_iter()
                    .filter(|v| v.is_object())
                    .filter_map(|v| serde_json::to_string(&v).ok())
                    .collect();
                if !items.is_empty() {
                    return Ok(items);
                }
                return Err("数组中未包含有效的对象条目".into());
            }
            Value::Object(obj) => {
                for key in ["data", "sources", "bookSources", "list", "rules", "replaceRules", "items"] {
                    if let Some(Value::Array(arr)) = obj.get(key) {
                        let items: Vec<String> = arr
                            .iter()
                            .filter(|v| v.is_object())
                            .filter_map(|v| serde_json::to_string(v).ok())
                            .collect();
                        if !items.is_empty() {
                            return Ok(items);
                        }
                    }
                }
                return Ok(vec![serde_json::to_string(&Value::Object(obj)).unwrap()]);
            }
            _ => return Err("顶层 JSON 必须是对象或数组".into()),
        }
    }
    let mut out = Vec::new();
    for line in cleaned.lines() {
        let l = line.trim();
        if l.is_empty() { continue; }
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(l) {
            if let Ok(s) = serde_json::to_string(&Value::Object(obj)) {
                out.push(s);
            }
        }
    }
    if out.is_empty() {
        return Err("无法解析为有效的 JSON 或 JSONL 对象列表".into());
    }
    Ok(out)
}

pub fn validate_source_json(raw: &str) -> ValidateResponse {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    match parse_source(raw, true) {
        Err(e) => errors.push(e),
        Ok(parsed) => {
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&parsed.payload) {
                if !parsed.is_js {
                    let has_search = obj.get("searchUrl").and_then(Value::as_str).map(|s| !s.trim().is_empty()).unwrap_or(false);
                    let has_explore = obj.get("exploreUrl").and_then(Value::as_str).map(|s| !s.trim().is_empty()).unwrap_or(false);
                    if !has_search && !has_explore {
                        warnings.push("缺少 searchUrl 和 exploreUrl".into());
                    }
                    if !obj.contains_key("ruleContent") {
                        warnings.push("缺少 ruleContent".into());
                    }
                    if !obj.contains_key("ruleToc") {
                        warnings.push("缺少 ruleToc".into());
                    }
                }
            }
        }
    }
    ValidateResponse {
        valid: errors.is_empty(),
        errors,
        warnings,
    }
}

pub fn detect_kind(body: &str) -> Option<&'static str> {
    let items = parse_source_list(body).ok()?;
    let first = items.first()?;
    let Value::Object(obj) = serde_json::from_str::<Value>(first).ok()? else {
        return None;
    };
    if obj.contains_key("bookSourceUrl") {
        return Some("bookSource");
    }
    if obj.contains_key("sourceUrl") {
        return Some("rssSource");
    }
    if obj.contains_key("pattern") {
        if obj.contains_key("style") || obj.contains_key("uuid") {
            return None;
        }
        return Some("replaceRule");
    }
    if obj.contains_key("name") && obj.contains_key("url") {
        return Some("httpTts");
    }
    None
}

pub fn parse_rss_source(raw: &str) -> Result<ParsedRssSource, String> {
    let cleaned = strip_bom(raw);
    if cleaned.len() > MAX_SOURCE_BYTES {
        return Err("订阅源超出 1 MiB 大小限制".into());
    }
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(cleaned) {
        if obj.contains_key("bookSourceUrl") {
            return Err("该对象是书源而非订阅源".into());
        }
    }
    parse_rss_source_lenient(cleaned)
}

pub fn rss_open_url(source_url: &str, sort_url: Option<&str>) -> Option<String> {
    let su = sort_url.map(str::trim).unwrap_or("");
    let candidate = if su.is_empty() || su.starts_with("@js:") || su.starts_with("<js>") {
        source_url.trim()
    } else {
        let first = su
            .split(|c| c == '\n' || c == '\r')
            .flat_map(|l| l.split("&&"))
            .map(str::trim)
            .find(|s| !s.is_empty())
            .unwrap_or(source_url.trim());
        first.split_once("::").map(|(_, u)| u.trim()).unwrap_or(first)
    };
    for c in [candidate, source_url.trim()] {
        if c.len() > 7 && (c[..7].eq_ignore_ascii_case("http://") || (c.len() > 8 && c[..8].eq_ignore_ascii_case("https://"))) {
            return Some(c.to_string());
        }
    }
    None
}

pub fn parse_replace_rules_json(body: &str) -> Result<Vec<ReplaceRule>, String> {
    let items = parse_source_list(body)?;
    let mut out = Vec::new();
    for raw in items {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) else { continue; };
        if let Some(rule) = map_obj_to_replace_rule(&obj) {
            if !rule.pattern.is_empty() {
                out.push(rule);
            }
        }
    }
    Ok(out)
}

fn json_bool(obj: &Map<String, Value>, key: &str, default: bool) -> bool {
    match obj.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().map(|v| v != 0).unwrap_or(default),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => true,
            "false" | "0" => false,
            _ => default,
        },
        _ => default,
    }
}

fn json_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key).and_then(|v| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

fn map_obj_to_replace_rule(obj: &Map<String, Value>) -> Option<ReplaceRule> {
    let pattern = json_str(obj, "pattern")?;
    if pattern.is_empty() { return None; }
    Some(ReplaceRule {
        id: json_str(obj, "id").unwrap_or_default(),
        name: json_str(obj, "name").unwrap_or_else(|| pattern.clone()),
        group: json_str(obj, "group").filter(|s| !s.trim().is_empty()),
        pattern,
        replacement: json_str(obj, "replacement").unwrap_or_default(),
        is_regex: json_bool(obj, "isRegex", true),
        scope: json_str(obj, "scope").filter(|s| !s.trim().is_empty()),
        exclude_scope: json_str(obj, "excludeScope").filter(|s| !s.trim().is_empty()),
        scope_title: json_bool(obj, "scopeTitle", false),
        scope_content: json_bool(obj, "scopeContent", true),
        is_enabled: json_bool(obj, "isEnabled", true),
        order: obj.get("order").and_then(Value::as_i64).unwrap_or(0) as i32,
        timeout_millisecond: obj.get("timeoutMillisecond").and_then(Value::as_i64).unwrap_or(3000),
        created_at: obj.get("createdAt").and_then(Value::as_i64).unwrap_or(0),
        updated_at: obj.get("updatedAt").and_then(Value::as_i64).unwrap_or(0),
    })
}

pub fn rewrite_source_url_in_payload(raw: &str, new_url: &str) -> String {
    if let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(raw) {
        obj.insert("bookSourceUrl".into(), Value::String(new_url.to_string()));
        return serde_json::to_string(&Value::Object(obj)).unwrap_or_else(|_| raw.to_string());
    }
    raw.to_string()
}

pub fn parse_source_compat(raw: &str) -> Result<ParsedSource, String> {
    parse_source_lenient(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_all_legado_kinds_and_excludes_highlight() {
        assert_eq!(detect_kind(r#"[{"bookSourceUrl":"https://a.com"}]"#), Some("bookSource"));
        assert_eq!(detect_kind(r#"[{"sourceUrl":"https://rss.com"}]"#), Some("rssSource"));
        assert_eq!(detect_kind(r#"[{"pattern":"ad","replacement":""}]"#), Some("replaceRule"));
        assert_eq!(detect_kind(r#"[{"pattern":"hl","style":"red"}]"#), None);
        assert_eq!(detect_kind(r#"[{"name":"tts","url":"https://tts.ex"}]"#), Some("httpTts"));
    }

    #[test]
    fn preserves_comic_and_audio_variant_tags() {
        let p = parse_source(r#"{"bookSourceUrl":"https://agg.ex##漫画版","bookSourceName":"Agg"}"#, true).unwrap();
        assert_eq!(p.id, "https://agg.ex##漫画版");
        let p2 = parse_source(r#"{"bookSourceUrl":"https://agg.ex##remark","bookSourceName":"Agg"}"#, true).unwrap();
        assert_eq!(p2.id, "https://agg.ex");
    }
}
