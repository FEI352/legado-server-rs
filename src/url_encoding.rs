use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};

const ILLEGAL_URL_SET: &AsciiSet = &CONTROLS
    .add(b'"')
    .add(b'<')
    .add(b'>')
    .add(b'{')
    .add(b'}')
    .add(b'|')
    .add(b'\\')
    .add(b'^')
    .add(b'`');

/// Encode RFC 3986 illegal literal characters (spaces, non-ASCII, `{ } " < > | \ ^ \``)
/// while leaving already-legal URL characters and percent escapes untouched.
pub fn encode_illegal_url_chars(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars() {
        if ch == ' ' {
            out.push_str("%20");
        } else if (ch as u32) > 127 || matches!(ch, '"' | '<' | '>' | '{' | '}' | '|' | '\\' | '^' | '`') {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            for encoded in utf8_percent_encode(s, ILLEGAL_URL_SET) {
                out.push_str(encoded);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn parse_tolerant_url(raw: &str) -> Result<url::Url, url::ParseError> {
    url::Url::parse(raw).or_else(|_| url::Url::parse(&encode_illegal_url_chars(raw)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_json_query_and_chinese() {
        let raw = "https://example.com/search?q=三体&variable={\"custom\":\"\"}";
        let enc = encode_illegal_url_chars(raw);
        assert!(enc.contains("%7B%22custom%22:%22%22%7D"));
        assert!(parse_tolerant_url(raw).is_ok());
    }
}
