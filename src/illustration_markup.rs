use once_cell::sync::Lazy;
use regex::Regex;
use scraper::{Html, Selector};

static IMG_TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)<img\b[^>]*>").unwrap());
static IMG_SELECTOR: Lazy<Selector> = Lazy::new(|| Selector::parse("img").unwrap());

const FORBIDDEN_SCHEMES: &[&str] = &[
    "javascript:",
    "data:",
    "vbscript:",
    "blob:",
    "file:",
    "about:",
    "chrome:",
];

pub fn escape_attribute(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn unescape_attribute(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub fn safe_http_url(candidate: &str, base_url: Option<&str>) -> Option<String> {
    let cleaned: String = candidate
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string();
    if cleaned.is_empty() {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    if FORBIDDEN_SCHEMES.iter().any(|s| lower.starts_with(s)) {
        return None;
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let encoded = crate::url_encoding::encode_illegal_url_chars(&cleaned);
        return url::Url::parse(&encoded).ok().map(|u| u.to_string());
    }
    if cleaned.starts_with("//") {
        let promoted = format!("https:{cleaned}");
        let encoded = crate::url_encoding::encode_illegal_url_chars(&promoted);
        return url::Url::parse(&encoded).ok().map(|u| u.to_string());
    }
    let base = base_url.and_then(|b| crate::url_encoding::parse_tolerant_url(b).ok())?;
    let encoded_rel = crate::url_encoding::encode_illegal_url_chars(&cleaned);
    let resolved = base.join(&encoded_rel).ok()?;
    if matches!(resolved.scheme(), "http" | "https") {
        Some(resolved.to_string())
    } else {
        None
    }
}

pub fn safe_tag(tag_html: &str, base_url: Option<&str>) -> Option<String> {
    let frag = Html::parse_fragment(tag_html);
    let el = frag.select(&IMG_SELECTOR).next()?;
    let candidate = ["data-src", "data-original", "src"]
        .iter()
        .find_map(|attr| el.value().attr(attr).map(str::trim).filter(|s| !s.is_empty()))?;
    let safe_url = safe_http_url(candidate, base_url)?;
    let alt = el
        .value()
        .attr("alt")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match alt {
        Some(a) => Some(format!(
            r#"<img src="{}" alt="{}">"#,
            escape_attribute(&safe_url),
            escape_attribute(a)
        )),
        None => Some(format!(r#"<img src="{}">"#, escape_attribute(&safe_url))),
    }
}

pub fn mask_illustrations(html: &str, base_url: Option<&str>) -> (String, Vec<String>) {
    let mut slots: Vec<String> = Vec::new();
    let masked = IMG_TAG_RE
        .replace_all(html, |caps: &regex::Captures<'_>| {
            if let Some(tag) = safe_tag(&caps[0], base_url) {
                let idx = slots.len();
                slots.push(tag);
                format!("\n@@LEGADO-ILLUSTRATION-{idx}@@\n")
            } else {
                String::new()
            }
        })
        .into_owned();
    (masked, slots)
}

pub fn restore_illustrations(lines: Vec<String>, slots: &[String]) -> String {
    if slots.is_empty() {
        return lines.join("\n\n");
    }
    let restored: Vec<String> = lines
        .into_iter()
        .map(|line| {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("@@LEGADO-ILLUSTRATION-") {
                if let Some(num_str) = rest.strip_suffix("@@") {
                    if let Ok(idx) = num_str.parse::<usize>() {
                        if let Some(tag) = slots.get(idx) {
                            return tag.clone();
                        }
                    }
                }
            }
            line
        })
        .collect();
    restored.join("\n\n")
}

pub fn urls_in(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    for m in IMG_TAG_RE.find_iter(content) {
        let frag = Html::parse_fragment(m.as_str());
        if let Some(el) = frag.select(&IMG_SELECTOR).next() {
            if let Some(src) = el.value().attr("src").map(str::trim).filter(|s| !s.is_empty()) {
                let unescaped = unescape_attribute(src);
                if unescaped.starts_with("http://") || unescaped.starts_with("https://") {
                    out.push(unescaped);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_and_sanitizes_images_and_blocks_xss() {
        let html = r#"<p>第一段</p><img data-src="/pic/1.jpg" onerror="alert(1)" alt="插图"><img src="javascript:alert(2)"><p>第二段</p>"#;
        let (masked, slots) = mask_illustrations(html, Some("https://ex.com/ch/1"));
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0], r#"<img src="https://ex.com/pic/1.jpg" alt="插图">"#);
        assert!(masked.contains("@@LEGADO-ILLUSTRATION-0@@"));
        assert_eq!(urls_in(&slots[0]), vec!["https://ex.com/pic/1.jpg"]);
    }
}
