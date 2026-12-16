use crate::models::ReplaceRule;
use once_cell::sync::Lazy;
use regex::{Regex, RegexBuilder};

static SCOPE_SPLIT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[\r\n,;+]+").unwrap());

/// Marker prepended to rule-runner errors caused by a login wall / trial-preview
/// response, so routes can distinguish them from ordinary scraping failures.
pub const LOCKED_PREVIEW_ERR_PREFIX: &str = "locked_preview:";

/// Detect chapter bodies that are only a trial/login-gated excerpt rather than
/// the full chapter. Such bodies must never be served from or written to the
/// persistent chapter cache.
pub fn is_locked_preview_content(content: &str) -> bool {
    let trimmed = content.trim();
    if trimmed.is_empty() || trimmed.chars().count() >= 600 {
        return false;
    }
    const MARKERS: &[&str] = &[
        "扫码下载起点读书APP",
        "扫码下载手机APP",
        "下载起点读书APP",
        "不再显示订阅提醒，自动订阅下一章",
        "新设备和新账号立享免费读",
        "试读结束",
        "登录后阅读完整",
        "登录后阅读全文",
        "请登录后阅读",
    ];
    MARKERS.iter().any(|m| trimmed.contains(m))
}

pub fn matches_scope(
    rule: &ReplaceRule,
    book_name: Option<&str>,
    source_url: Option<&str>,
    source_name: Option<&str>,
) -> bool {
    if !rule.is_enabled {
        return false;
    }
    let targets: Vec<&str> = [book_name, source_url, source_name]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    if let Some(excl) = rule.exclude_scope.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        for tok in SCOPE_SPLIT_RE.split(excl).map(str::trim).filter(|s| !s.is_empty()) {
            if match_token(tok, &targets) {
                return false;
            }
        }
    }
    let Some(scope) = rule.scope.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    for tok in SCOPE_SPLIT_RE.split(scope).map(str::trim).filter(|s| !s.is_empty()) {
        if match_token(tok, &targets) {
            return true;
        }
    }
    false
}

fn match_token(token: &str, targets: &[&str]) -> bool {
    for target in targets {
        if target.eq_ignore_ascii_case(token) {
            return true;
        }
        if target.contains(token) {
            return true;
        }
        if let Ok(re) = RegexBuilder::new(token).case_insensitive(true).build() {
            if re.is_match(target) {
                return true;
            }
        }
    }
    false
}

pub fn filter_rules_for_scope(
    rules: &[ReplaceRule],
    book_name: Option<&str>,
    source_url: Option<&str>,
    source_name: Option<&str>,
) -> Vec<ReplaceRule> {
    let mut matched: Vec<ReplaceRule> = rules
        .iter()
        .filter(|r| matches_scope(r, book_name, source_url, source_name))
        .cloned()
        .collect();
    matched.sort_by_key(|r| (r.order, r.created_at));
    matched
}

pub fn process_content<F>(
    text: &str,
    rules: &[ReplaceRule],
    book_name: Option<&str>,
    chapter_title: Option<&str>,
    mut js_eval: Option<F>,
) -> (String, Vec<String>)
where
    F: FnMut(&str, &str, Option<&str>, Option<&str>) -> Option<String>,
{
    let mut sorted: Vec<&ReplaceRule> = rules
        .iter()
        .filter(|r| r.is_enabled && !r.pattern.is_empty() && r.scope_content)
        .collect();
    sorted.sort_by_key(|r| (r.order, r.created_at));
    apply_rules(text, &sorted, book_name, chapter_title, &mut js_eval)
}

pub fn process_title<F>(
    title: &str,
    rules: &[ReplaceRule],
    book_name: Option<&str>,
    mut js_eval: Option<F>,
) -> (String, Vec<String>)
where
    F: FnMut(&str, &str, Option<&str>, Option<&str>) -> Option<String>,
{
    let mut sorted: Vec<&ReplaceRule> = rules
        .iter()
        .filter(|r| r.is_enabled && !r.pattern.is_empty() && r.scope_title)
        .collect();
    sorted.sort_by_key(|r| (r.order, r.created_at));
    apply_rules(title, &sorted, book_name, Some(title), &mut js_eval)
}

fn apply_rules<F>(
    input: &str,
    rules: &[&ReplaceRule],
    book_name: Option<&str>,
    chapter_title: Option<&str>,
    js_eval: &mut Option<F>,
) -> (String, Vec<String>)
where
    F: FnMut(&str, &str, Option<&str>, Option<&str>) -> Option<String>,
{
    let mut current = input.to_string();
    let mut applied = Vec::new();
    for rule in rules {
        let next = apply_single(&current, rule, book_name, chapter_title, js_eval);
        if next != current {
            applied.push(rule.name.clone());
            current = next;
        }
    }
    (current, applied)
}

fn extract_js_replacement(repl: &str) -> Option<&str> {
    let trimmed = repl.trim();
    if let Some(rest) = trimmed.strip_prefix("@js:") {
        return Some(rest.trim());
    }
    if trimmed.starts_with("<js>") && trimmed.ends_with("</js>") {
        return Some(trimmed[4..trimmed.len() - 5].trim());
    }
    None
}

fn apply_single<F>(
    text: &str,
    rule: &ReplaceRule,
    book_name: Option<&str>,
    chapter_title: Option<&str>,
    js_eval: &mut Option<F>,
) -> String
where
    F: FnMut(&str, &str, Option<&str>, Option<&str>) -> Option<String>,
{
    if !rule.is_regex {
        return text.replace(&rule.pattern, &rule.replacement);
    }
    if let Some(js_code) = extract_js_replacement(&rule.replacement) {
        if let Some(eval_fn) = js_eval.as_mut() {
            if let Ok(re) = fancy_regex::Regex::new(&rule.pattern) {
                let mut out = String::with_capacity(text.len());
                let mut last = 0usize;
                for m in re.find_iter(text).flatten() {
                    out.push_str(&text[last..m.start()]);
                    let repl = eval_fn(js_code, m.as_str(), book_name, chapter_title)
                        .unwrap_or_else(|| m.as_str().to_string());
                    out.push_str(&repl);
                    last = m.end();
                }
                out.push_str(&text[last..]);
                return out;
            }
        }
    }
    if let Ok(re) = Regex::new(&rule.pattern) {
        return re.replace_all(text, rule.replacement.as_str()).into_owned();
    }
    if let Ok(re) = fancy_regex::Regex::new(&rule.pattern) {
        return re.replace_all(text, rule.replacement.as_str()).into_owned();
    }
    text.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_rule(pat: &str, repl: &str, is_regex: bool) -> ReplaceRule {
        ReplaceRule {
            id: "1".into(),
            name: "r1".into(),
            group: None,
            pattern: pat.into(),
            replacement: repl.into(),
            is_regex,
            scope: None,
            exclude_scope: None,
            scope_title: true,
            scope_content: true,
            is_enabled: true,
            order: 0,
            timeout_millisecond: 3000,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn scope_exclude_beats_scope_and_replaces_regex() {
        let mut r = mk_rule(r"\[AD:(\d+)\]", "($1)", true);
        r.scope = Some("测试书".into());
        r.exclude_scope = Some("https://blocked.ex".into());
        assert!(matches_scope(&r, Some("测试书"), Some("https://ok.ex"), None));
        assert!(!matches_scope(&r, Some("测试书"), Some("https://blocked.ex"), None));

        let (cleaned, names) = process_content::<fn(&str, &str, Option<&str>, Option<&str>) -> Option<String>>(
            "hello [AD:42] world",
            &[r],
            Some("测试书"),
            None,
            None,
        );
        assert_eq!(cleaned, "hello (42) world");
        assert_eq!(names, vec!["r1"]);
    }

    #[test]
    fn detects_qidian_locked_preview_but_not_real_chapters() {
        let preview = "砰！砰！\n\n链刃在身边劈开一条豁口。\n\n不再显示订阅提醒，自动订阅下一章\n\n扫码下载手机APP\n\n扫码下载起点读书APP\n\n新设备和新账号立享免费读";
        assert!(is_locked_preview_content(preview));
        assert!(is_locked_preview_content("请登录后阅读全文，登录后阅读完整内容"));

        let short_normal = "第一章 绯红\n\n这是一段正常的短章节正文，没有任何锁定或下载提示。";
        assert!(!is_locked_preview_content(short_normal));

        let long_chapter = format!("{}扫码下载起点读书APP", "长".repeat(700));
        assert!(!is_locked_preview_content(&long_chapter));
    }
}
