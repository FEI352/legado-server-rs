use std::collections::BTreeMap;

/// Default headers sent when fetching book sources (unless overridden by config or source).
pub fn default_headers() -> Vec<(String, String)> {
    vec![
        ("User-Agent".to_string(), "LegadoServer/0.1".to_string()),
        ("Accept-Encoding".to_string(), "gzip, deflate".to_string()),
    ]
}

/// Merge multiple header layers where later layers override earlier ones (case-insensitive),
/// preserving insertion order and the casing of the winning layer.
pub fn merge_layers(layers: &[&[(String, String)]]) -> Vec<(String, String)> {
    let mut merged: Vec<(String, String)> = Vec::new();
    for layer in layers {
        for (raw_name, value) in *layer {
            let name = raw_name.trim();
            if name.is_empty() {
                continue;
            }
            if let Some(pos) = merged.iter().position(|(k, _)| k.eq_ignore_ascii_case(name)) {
                merged.remove(pos);
            }
            merged.push((name.to_string(), value.clone()));
        }
    }
    merged
}

pub fn merge_maps(layers: &[&BTreeMap<String, String>]) -> Vec<(String, String)> {
    let vecs: Vec<Vec<(String, String)>> = layers
        .iter()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .collect();
    let refs: Vec<&[(String, String)]> = vecs.iter().map(|v| v.as_slice()).collect();
    merge_layers(&refs)
}

pub fn resolve_headers(
    defaults: &[(String, String)],
    source_headers: &[(String, String)],
    url_headers: &[(String, String)],
) -> Vec<(String, String)> {
    merge_layers(&[defaults, source_headers, url_headers])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_insensitive_override_preserves_winner_casing() {
        let d = default_headers();
        let src = vec![("user-agent".into(), "CustomUA/2.0".into())];
        let u = vec![("Referer".into(), "https://example.com".into())];
        let merged = resolve_headers(&d, &src, &u);
        assert_eq!(merged.len(), 3);
        assert!(merged.iter().any(|(k, v)| k == "user-agent" && v == "CustomUA/2.0"));
        assert!(!merged.iter().any(|(k, _)| k == "User-Agent"));
        assert!(merged.iter().any(|(k, v)| k == "Referer" && v == "https://example.com"));
    }
}
