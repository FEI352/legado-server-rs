use once_cell::sync::Lazy;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex as StdMutex;
use std::time::Duration;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex as AsyncMutex;

const FOCK_JS_URL: &str = "https://qdfepccdn.qidian.com/www.qidian.com/fock/116594983210.js";
const FOCK_JS_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const HELPER_SCRIPT: &str = include_str!("qidian_fock_helper.cjs");

static FOCK_JS_CACHE: Lazy<AsyncMutex<Option<String>>> = Lazy::new(|| AsyncMutex::new(None));
static TEMP_FILES: Lazy<StdMutex<Option<TempPaths>>> = Lazy::new(|| StdMutex::new(None));

#[derive(Debug, Clone)]
struct TempPaths {
    helper: PathBuf,
    fock: PathBuf,
}

#[derive(Debug, Clone)]
pub struct EncryptedChapter {
    pub content: String,
    pub fkp: String,
    pub chapter_id: String,
}

/// Extract qidian's Fock-encrypted chapter payload from `vite-plugin-ssr_pageContext` JSON.
pub fn extract_encrypted_chapter(html: &str) -> Option<EncryptedChapter> {
    let marker = html.find("vite-plugin-ssr_pageContext")?;
    let tag_open_end = html[marker..].find('>')? + marker;
    let script_close = html[tag_open_end + 1..].find("</script>")? + tag_open_end + 1;
    let json_text = html[tag_open_end + 1..script_close].trim();
    let val: Value = serde_json::from_str(json_text).ok()?;
    let ci = val
        .get("pageContext")
        .and_then(|v| v.get("pageProps"))
        .and_then(|v| v.get("pageData"))
        .and_then(|v| v.get("chapterInfo"))?;
    let content = ci.get("content").and_then(Value::as_str).filter(|s| !s.is_empty())?;
    let fkp = ci.get("fkp").and_then(Value::as_str).filter(|s| !s.is_empty())?;
    let chapter_id = match ci.get("chapterId") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => return None,
    };
    Some(EncryptedChapter {
        content: content.to_string(),
        fkp: fkp.to_string(),
        chapter_id,
    })
}

pub fn extract_cookie_value(cookie_header: &str, target: &str) -> Option<String> {
    for part in cookie_header.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == target {
                let val = v.trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn node_bin() -> String {
    let preferred = PathBuf::from("/usr/local/bin/node");
    if preferred.exists() {
        preferred.to_string_lossy().into_owned()
    } else {
        "node".to_string()
    }
}

async fn load_fock_js(client: &reqwest::Client) -> Result<String, String> {
    if let Some(js) = FOCK_JS_CACHE.lock().await.as_ref() {
        return Ok(js.clone());
    }
    let resp = client
        .get(FOCK_JS_URL)
        .header(reqwest::header::USER_AGENT, FOCK_JS_UA)
        .header(reqwest::header::REFERER, "https://www.qidian.com/")
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("获取 Fock 脚本失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("获取 Fock 脚本失败: HTTP {}", resp.status().as_u16()));
    }
    let js = resp.text().await.map_err(|e| format!("读取 Fock 脚本失败: {e}"))?;
    if js.len() < 10_000 || !js.contains("Fock") || !js.contains("setupUserKey") {
        return Err("Fock 脚本内容异常".to_string());
    }
    *FOCK_JS_CACHE.lock().await = Some(js.clone());
    Ok(js)
}

fn write_atomic(path: &PathBuf, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("写入临时脚本失败: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("替换临时脚本失败: {e}"))
}

fn ensure_temp_files(fock_js: &str) -> Result<TempPaths, String> {
    let mut guard = TEMP_FILES.lock().map_err(|_| "临时脚本缓存锁异常".to_string())?;
    if let Some(paths) = guard.as_ref() {
        let same_len = std::fs::metadata(&paths.fock)
            .map(|m| m.len() == fock_js.len() as u64)
            .unwrap_or(false);
        if same_len && paths.helper.exists() {
            return Ok(paths.clone());
        }
    }
    let dir = std::env::temp_dir();
    let pid = std::process::id();
    let helper = dir.join(format!("legado-qidian-fock-helper-{pid}.cjs"));
    let fock = dir.join(format!("legado-qidian-fock-{pid}.js"));
    write_atomic(&helper, HELPER_SCRIPT.as_bytes())?;
    write_atomic(&fock, fock_js.as_bytes())?;
    let paths = TempPaths { helper, fock };
    *guard = Some(paths.clone());
    Ok(paths)
}

/// Decrypt a qidian Fock chapter. Returns Ok(None) when the page has no Fock payload.
pub async fn decrypt_chapter(
    client: &reqwest::Client,
    html: &str,
    cookie_header: &str,
) -> Result<Option<String>, String> {
    let Some(enc) = extract_encrypted_chapter(html) else {
        return Ok(None);
    };
    let Some(ywguid) = extract_cookie_value(cookie_header, "ywguid") else {
        return Err("Cookie 中缺少 ywguid".to_string());
    };
    let fock_js = load_fock_js(client).await?;
    let paths = ensure_temp_files(&fock_js)?;
    let payload = serde_json::json!({
        "ywguid": ywguid,
        "fkp": enc.fkp,
        "content": enc.content,
        "chapterId": enc.chapter_id,
    });
    let mut child = tokio::process::Command::new(node_bin())
        .arg(&paths.helper)
        .arg(&paths.fock)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("启动 Fock 解密进程失败: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(payload.to_string().as_bytes())
            .await
            .map_err(|e| format!("写入 Fock 解密输入失败: {e}"))?;
        let _ = stdin.shutdown().await;
    }
    let out = tokio::time::timeout(Duration::from_secs(15), child.wait_with_output())
        .await
        .map_err(|_| "Fock 解密超时".to_string())?
        .map_err(|e| format!("Fock 解密进程失败: {e}"))?;
    let parsed: Value = serde_json::from_slice(&out.stdout).map_err(|e| {
        let err_tail: String = String::from_utf8_lossy(&out.stderr).trim().chars().take(200).collect();
        format!("Fock 解密输出无效: {e} ({err_tail})")
    })?;
    if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
        let msg = parsed.get("error").and_then(Value::as_str).unwrap_or("unknown");
        return Err(format!("Fock 解密失败: {msg}"));
    }
    let content = parsed
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if content.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(content))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_chapter_payload_from_vite_ssr_json() {
        let html = r#"<html><script id="vite-plugin-ssr_pageContext" type="application/json">{"pageContext":{"pageProps":{"pageData":{"chapterInfo":{"content":"cipher","fkp":"Zm9v","chapterId":877833469}}}}}</script></html>"#;
        let enc = extract_encrypted_chapter(html).expect("payload");
        assert_eq!(enc.content, "cipher");
        assert_eq!(enc.fkp, "Zm9v");
        assert_eq!(enc.chapter_id, "877833469");
    }

    #[test]
    fn returns_none_without_payload() {
        assert!(extract_encrypted_chapter("<html><body>plain</body></html>").is_none());
    }

    #[test]
    fn reads_cookie_value_without_exposing_others() {
        let c = "a=1; ywguid=abc123; _csrfToken=zzz";
        assert_eq!(extract_cookie_value(c, "ywguid").as_deref(), Some("abc123"));
        assert_eq!(extract_cookie_value(c, "missing"), None);
    }
}
