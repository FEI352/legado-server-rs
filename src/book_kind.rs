use base64::Engine;
use serde_json::Value;

pub const LOC_BOOK_SOURCE_ID: &str = "loc_book";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookKind {
    Novel,
    Comic,
    Audio,
    Local,
}

impl BookKind {
    pub fn wire(self) -> &'static str {
        match self {
            BookKind::Novel => "novel",
            BookKind::Comic => "comic",
            BookKind::Audio => "audio",
            BookKind::Local => "local",
        }
    }

    pub fn from_wire(value: Option<&str>) -> Self {
        match value.map(|s| s.trim().to_lowercase()).as_deref() {
            Some("comic") => BookKind::Comic,
            Some("audio") => BookKind::Audio,
            Some("local") => BookKind::Local,
            _ => BookKind::Novel,
        }
    }

    pub fn from_source_payload(payload: Option<&str>) -> Self {
        let Some(raw) = payload.map(str::trim).filter(|s| !s.is_empty()) else {
            return BookKind::Novel;
        };
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(raw) else {
            return BookKind::Novel;
        };
        let t = match obj.get("bookSourceType") {
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::String(s)) => s.trim().to_string(),
            _ => return BookKind::Novel,
        };
        match t.as_str() {
            "2" => BookKind::Comic,
            "1" => BookKind::Audio,
            _ => BookKind::Novel,
        }
    }

    pub fn from_tab(tab: Option<&str>) -> Self {
        match tab {
            Some("漫画") => BookKind::Comic,
            Some("听书") => BookKind::Audio,
            _ => BookKind::Novel,
        }
    }

    pub fn is_local_ref(source_id: Option<&str>, book_url: Option<&str>) -> bool {
        source_id == Some(LOC_BOOK_SOURCE_ID)
            || book_url.unwrap_or("").starts_with("local://")
    }

    pub fn resolve_or_none(
        explicit: Option<&str>,
        book_url: Option<&str>,
        source_payload: Option<&str>,
    ) -> Option<String> {
        if let Some(norm) = explicit
            .map(|s| s.trim().to_lowercase())
            .filter(|s| matches!(s.as_str(), "comic" | "audio" | "novel"))
        {
            return Some(norm);
        }
        let url = book_url.filter(|s| !s.trim().is_empty())?;
        let by_tab = Self::from_tab(ShelfKind::decode_tab(Some(url)).as_deref());
        if by_tab != BookKind::Novel {
            return Some(by_tab.wire().to_string());
        }
        let by_source = Self::from_source_payload(source_payload);
        if by_source != BookKind::Novel {
            return Some(by_source.wire().to_string());
        }
        None
    }

    pub fn resolve(
        explicit: Option<&str>,
        book_url: Option<&str>,
        source_payload: Option<&str>,
    ) -> String {
        Self::resolve_or_none(explicit, book_url, source_payload)
            .unwrap_or_else(|| BookKind::Novel.wire().to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShelfKind {
    Online,
    Local,
    Audio,
    Comic,
}

impl ShelfKind {
    const BASE64_ANCHOR: &'static str = "eyJ";

    pub fn of(
        book_url: Option<&str>,
        origin: Option<&str>,
        book_type: Option<&str>,
    ) -> Self {
        if Self::is_local_book(book_url, origin, book_type) {
            return ShelfKind::Local;
        }
        match Self::decode_tab(book_url).as_deref() {
            Some("听书") => ShelfKind::Audio,
            Some("漫画") => ShelfKind::Comic,
            _ => ShelfKind::Online,
        }
    }

    pub fn is_local_book(
        book_url: Option<&str>,
        origin: Option<&str>,
        book_type: Option<&str>,
    ) -> bool {
        let u = book_url.unwrap_or("");
        let o = origin.unwrap_or("");
        let u_low = u.to_ascii_lowercase();
        let o_low = o.to_ascii_lowercase();
        u_low.starts_with("content://")
            || u_low.starts_with("file://")
            || o_low.starts_with("webdav::")
            || o_low.starts_with("loc_book")
            || book_type.map(str::trim) == Some("264")
    }

    pub fn decode_tab(book_url: Option<&str>) -> Option<String> {
        let u = book_url?;
        let start = u.find(Self::BASE64_ANCHOR)?;
        let rest = &u[start..];
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')))
            .unwrap_or(rest.len());
        let payload = &rest[..end];
        if payload.is_empty() {
            return None;
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .ok()?;
        let text = String::from_utf8(decoded).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        v.get("tab")?.as_str().map(|s| s.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_tab_from_legado_base64_book_url() {
        let raw = r#"{"book_id":"123","tab":"漫画"}"#;
        let b64 = base64::engine::general_purpose::STANDARD.encode(raw);
        let url = format!("data:;base64,{b64},{{\"type\":\"demo\"}}");
        assert_eq!(ShelfKind::decode_tab(Some(&url)).as_deref(), Some("漫画"));
        assert_eq!(BookKind::resolve(None, Some(&url), None), "comic");
        assert_eq!(ShelfKind::of(Some(&url), Some("agg"), None), ShelfKind::Comic);
    }

    #[test]
    fn local_book_takes_precedence() {
        assert_eq!(
            ShelfKind::of(Some("content://com.android.file/1"), Some("local"), Some("264")),
            ShelfKind::Local
        );
    }
}
