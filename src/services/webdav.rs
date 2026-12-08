use crate::auth::AuthService;
use crate::illustration_markup::escape_attribute;
use crate::models::{WebDavEntry, WebDavInfoResponse};
use crate::services::media_bytes::respond_file_range;
use axum::body::Body;
use axum::http::header::{ALLOW, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use dashmap::DashMap;
use futures::StreamExt;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

#[derive(Clone)]
struct DavLock {
    token: String,
    owner: String,
    depth: String,
    timeout_secs: u64,
    expires_at: Instant,
}

#[derive(Clone)]
pub struct WebDavService {
    pub root: PathBuf,
    locks: Arc<DashMap<String, DavLock>>,
}

impl WebDavService {
    pub fn new(root: PathBuf) -> Self {
        let _ = fs::create_dir_all(&root);
        Self {
            root: normalize_path(&root),
            locks: Arc::new(DashMap::new()),
        }
    }

    pub fn resolve(&self, raw_rel: &str) -> Result<PathBuf, String> {
        if raw_rel.contains('\0') || raw_rel.contains('\\') {
            return Err("非法路径".into());
        }
        let cleaned = raw_rel.trim().trim_matches('/');
        if cleaned.is_empty() {
            return Ok(self.root.clone());
        }
        let mut target = self.root.clone();
        for seg in cleaned.split('/') {
            if seg.is_empty() || seg == "." { continue; }
            if seg == ".." {
                return Err("路径不允许包含 ..".into());
            }
            target.push(seg);
        }
        let norm = normalize_path(&target);
        if !norm.starts_with(&self.root) {
            return Err("路径越出 WebDAV 根目录".into());
        }
        Ok(norm)
    }

    pub fn relative_of(&self, path: &Path) -> String {
        let norm = normalize_path(path);
        norm.strip_prefix(&self.root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default()
    }

    pub fn info(&self, rel_path: Option<&str>) -> Result<WebDavInfoResponse, String> {
        let rel = rel_path.unwrap_or("").trim().trim_matches('/');
        let target = self.resolve(rel)?;
        if !target.is_dir() {
            return Err("目录不存在".into());
        }
        let mut entries = Vec::new();
        let mut file_count = 0i32;
        let mut dir_count = 0i32;
        let mut total_bytes = 0i64;
        if let Ok(rd) = fs::read_dir(&target) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with(".webdav-upload-") {
                    continue;
                }
                let p = e.path();
                let meta = match e.metadata() { Ok(m) => m, Err(_) => continue };
                let is_dir = meta.is_dir();
                let sz = if is_dir { 0 } else { meta.len() as i64 };
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                if is_dir { dir_count += 1; } else { file_count += 1; total_bytes += sz; }
                entries.push(WebDavEntry {
                    name,
                    path: self.relative_of(&p),
                    directory: is_dir,
                    size: sz,
                    modified_at: modified,
                });
            }
        }
        entries.sort_by(|a, b| {
            b.directory
                .cmp(&a.directory)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        let parent = if rel.is_empty() {
            None
        } else {
            Some(rel.rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default())
        };
        Ok(WebDavInfoResponse {
            url: "/webdav".into(),
            directory: self.root.display().to_string(),
            path: rel.to_string(),
            parent,
            file_count,
            directory_count: dir_count,
            total_bytes,
            entries,
        })
    }

    pub async fn handle_dav(&self, auth: &AuthService, req: Request<Body>) -> Response {
        let method = req.method().clone();
        let headers = req.headers().clone();
        let raw_path = req.uri().path().to_string();

        if method == Method::OPTIONS {
            return Response::builder()
                .status(StatusCode::OK)
                .header("DAV", "1, 2")
                .header(ALLOW, "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, PROPFIND, PROPPATCH, COPY, MOVE, LOCK, UNLOCK")
                .header("MS-Author-Via", "DAV")
                .body(Body::empty())
                .unwrap();
        }

        let is_write = !matches!(method.as_str(), "GET" | "HEAD" | "PROPFIND");
        if let Err(resp) = auth.require_webdav_auth(&headers, is_write) {
            return resp;
        }

        let stripped = raw_path
            .strip_prefix("/webdav")
            .unwrap_or(&raw_path);
        let decoded = percent_encoding::percent_decode_str(stripped)
            .decode_utf8_lossy()
            .into_owned();
        let rel = decoded.trim_matches('/').to_string();
        let target = match self.resolve(&rel) {
            Ok(p) => p,
            Err(_) => return StatusCode::FORBIDDEN.into_response(),
        };

        match method.as_str() {
            "PROPFIND" => self.handle_propfind(&target, &headers),
            "PROPPATCH" => self.handle_proppatch(&rel, &target),
            "GET" => self.handle_get(&rel, &target, &headers).await,
            "HEAD" => self.handle_head(&target),
            "PUT" => self.handle_put(&rel, &target, req.into_body()).await,
            "DELETE" => self.handle_delete(&rel, &target),
            "MKCOL" => self.handle_mkcol(&rel, &target),
            "COPY" => self.handle_copy_move(&rel, &target, &headers, false),
            "MOVE" => self.handle_copy_move(&rel, &target, &headers, true),
            "LOCK" => self.handle_lock(&rel, &target, &headers, req.into_body()).await,
            "UNLOCK" => self.handle_unlock(&rel, &headers),
            _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        }
    }

    fn handle_propfind(&self, target: &Path, headers: &HeaderMap) -> Response {
        if !target.exists() {
            return StatusCode::NOT_FOUND.into_response();
        }
        let depth = headers
            .get("depth")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_else(|| "infinity".into());
        if target.is_dir() && depth == "infinity" {
            return Response::builder()
                .status(StatusCode::FORBIDDEN)
                .header(CONTENT_TYPE, "application/xml; charset=UTF-8")
                .body(Body::from(r#"<?xml version="1.0" encoding="utf-8"?><D:error xmlns:D="DAV:"><D:propfind-finite-depth/></D:error>"#))
                .unwrap();
        }
        let mut items = vec![target.to_path_buf()];
        if target.is_dir() && depth == "1" {
            if let Ok(rd) = fs::read_dir(target) {
                let mut children: Vec<PathBuf> = rd
                    .flatten()
                    .filter(|e| !e.file_name().to_string_lossy().starts_with(".webdav-upload-"))
                    .map(|e| e.path())
                    .collect();
                children.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
                items.extend(children);
            }
        }
        let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">\n");
        for p in items {
            xml.push_str(&self.render_propfind_item(&p));
        }
        xml.push_str("</D:multistatus>\n");
        Response::builder()
            .status(StatusCode::MULTI_STATUS)
            .header(CONTENT_TYPE, "application/xml; charset=UTF-8")
            .body(Body::from(xml))
            .unwrap()
    }

    fn render_propfind_item(&self, path: &Path) -> String {
        let rel = self.relative_of(path);
        let is_dir = path.is_dir();
        let href = dav_href(&rel, is_dir);
        let display = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "webdav".into());
        let meta = fs::metadata(path).ok();
        let modified_sys = meta.as_ref().and_then(|m| m.modified().ok()).unwrap_or(SystemTime::UNIX_EPOCH);
        let last_mod = httpdate::fmt_http_date(modified_sys);
        let created_iso = chrono::DateTime::<chrono::Utc>::from(modified_sys).to_rfc3339();
        let res_type = if is_dir { "<D:collection/>" } else { "" };
        let extra = if is_dir {
            "<D:getcontenttype>httpd/unix-directory</D:getcontenttype>".to_string()
        } else {
            let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            format!("<D:getcontentlength>{len}</D:getcontentlength><D:getcontenttype>{mime}</D:getcontenttype>")
        };
        let lock_xml = self
            .locks
            .get(&rel)
            .filter(|l| l.expires_at > Instant::now())
            .map(|l| render_activelock(&l))
            .unwrap_or_default();

        format!(
            "  <D:response><D:href>{href}</D:href><D:propstat><D:prop><D:displayname>{}</D:displayname><D:resourcetype>{res_type}</D:resourcetype><D:getlastmodified>{last_mod}</D:getlastmodified><D:creationdate>{created_iso}</D:creationdate>{extra}<D:supportedlock><D:lockentry><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockentry></D:supportedlock><D:lockdiscovery>{lock_xml}</D:lockdiscovery></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>\n",
            escape_attribute(&display)
        )
    }

    fn handle_proppatch(&self, rel: &str, target: &Path) -> Response {
        if !target.exists() {
            return StatusCode::NOT_FOUND.into_response();
        }
        let href = dav_href(rel, target.is_dir());
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>{href}</D:href><D:propstat><D:prop/><D:status>HTTP/1.1 403 Forbidden</D:status></D:propstat></D:response></D:multistatus>"
        );
        Response::builder()
            .status(StatusCode::MULTI_STATUS)
            .header(CONTENT_TYPE, "application/xml; charset=UTF-8")
            .body(Body::from(xml))
            .unwrap()
    }

    async fn handle_get(&self, rel: &str, target: &Path, headers: &HeaderMap) -> Response {
        if !target.exists() {
            return StatusCode::NOT_FOUND.into_response();
        }
        if target.is_dir() {
            let mut rows = String::new();
            if !rel.is_empty() {
                let parent = rel.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
                rows.push_str(&format!("<li><a href=\"{}\">../</a></li>", dav_href(parent, true)));
            }
            if let Ok(rd) = fs::read_dir(target) {
                let mut entries: Vec<_> = rd.flatten().collect();
                entries.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
                for e in entries {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.starts_with(".webdav-upload-") { continue; }
                    let p = e.path();
                    let is_dir = p.is_dir();
                    let href = dav_href(&self.relative_of(&p), is_dir);
                    let suffix = if is_dir { "/" } else { "" };
                    rows.push_str(&format!("<li><a href=\"{href}\">{}{suffix}</a></li>", escape_attribute(&name)));
                }
            }
            let html = format!(
                "<!doctype html><html><head><meta charset=\"utf-8\"><title>WebDAV /{}</title><style>body{{background:#0f172a;color:#e2e8f0;font-family:sans-serif;padding:24px}}a{{color:#38bdf8;text-decoration:none}}li{{margin:6px 0}}</style></head><body><h2>WebDAV /{}</h2><ul>{rows}</ul></body></html>",
                escape_attribute(rel),
                escape_attribute(rel),
            );
            return Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "text/html; charset=UTF-8")
                .body(Body::from(html))
                .unwrap();
        }
        let mime = mime_guess::from_path(target).first_or_octet_stream();
        respond_file_range(target, mime.as_ref(), headers, None, None).await
    }

    fn handle_head(&self, target: &Path) -> Response {
        if !target.exists() {
            return StatusCode::NOT_FOUND.into_response();
        }
        let len = if target.is_dir() { 0 } else { fs::metadata(target).map(|m| m.len()).unwrap_or(0) };
        let mime = if target.is_dir() {
            "httpd/unix-directory".to_string()
        } else {
            mime_guess::from_path(target).first_or_octet_stream().to_string()
        };
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_LENGTH, len.to_string())
            .header(CONTENT_TYPE, mime)
            .body(Body::empty())
            .unwrap()
    }

    async fn handle_put(&self, rel: &str, target: &Path, body: Body) -> Response {
        if rel.is_empty() { return StatusCode::FORBIDDEN.into_response(); }
        if target.is_dir() { return StatusCode::METHOD_NOT_ALLOWED.into_response(); }
        let Some(parent) = target.parent() else { return StatusCode::CONFLICT.into_response(); };
        if parent.exists() && !parent.is_dir() {
            return StatusCode::CONFLICT.into_response();
        }
        if fs::create_dir_all(parent).is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let existed = target.exists();
        let tmp = parent.join(format!(".webdav-upload-{}.part", Uuid::new_v4()));
        let Ok(mut f) = tokio::fs::File::create(&tmp).await else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(b) => {
                    if f.write_all(&b).await.is_err() {
                        let _ = fs::remove_file(&tmp);
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                }
                Err(_) => {
                    let _ = fs::remove_file(&tmp);
                    return StatusCode::BAD_REQUEST.into_response();
                }
            }
        }
        let _ = f.flush().await;
        drop(f);
        if fs::rename(&tmp, target).is_err() {
            let _ = fs::remove_file(&tmp);
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        if existed { StatusCode::NO_CONTENT.into_response() } else { StatusCode::CREATED.into_response() }
    }

    fn handle_delete(&self, rel: &str, target: &Path) -> Response {
        if rel.is_empty() { return StatusCode::FORBIDDEN.into_response(); }
        if !target.exists() { return StatusCode::NOT_FOUND.into_response(); }
        let res = if target.is_dir() { fs::remove_dir_all(target) } else { fs::remove_file(target) };
        self.locks.remove(rel);
        if res.is_ok() { StatusCode::NO_CONTENT.into_response() } else { StatusCode::INTERNAL_SERVER_ERROR.into_response() }
    }

    fn handle_mkcol(&self, rel: &str, target: &Path) -> Response {
        if rel.is_empty() { return StatusCode::FORBIDDEN.into_response(); }
        if target.exists() { return StatusCode::METHOD_NOT_ALLOWED.into_response(); }
        let Some(parent) = target.parent() else { return StatusCode::CONFLICT.into_response(); };
        if !parent.is_dir() { return StatusCode::CONFLICT.into_response(); }
        if fs::create_dir(target).is_ok() { StatusCode::CREATED.into_response() } else { StatusCode::INTERNAL_SERVER_ERROR.into_response() }
    }

    fn handle_copy_move(&self, rel: &str, src: &Path, headers: &HeaderMap, is_move: bool) -> Response {
        if !src.exists() { return StatusCode::NOT_FOUND.into_response(); }
        let Some(dest_hdr) = headers.get("destination").and_then(|v| v.to_str().ok()) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let dest_path_str = if let Ok(u) = url::Url::parse(dest_hdr.trim()) {
            u.path().to_string()
        } else {
            dest_hdr.trim().to_string()
        };
        let Some(stripped) = dest_path_str.strip_prefix("/webdav") else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        let decoded = percent_encoding::percent_decode_str(stripped).decode_utf8_lossy().into_owned();
        let dest_rel = decoded.trim_matches('/');
        let Ok(dest) = self.resolve(dest_rel) else { return StatusCode::FORBIDDEN.into_response(); };
        if dest.starts_with(src) { return StatusCode::FORBIDDEN.into_response(); }
        if !dest.parent().map(|p| p.is_dir()).unwrap_or(false) {
            return StatusCode::CONFLICT.into_response();
        }
        let overwrite = headers
            .get("overwrite")
            .and_then(|v| v.to_str().ok())
            .map(|s| !s.trim().eq_ignore_ascii_case("F"))
            .unwrap_or(true);
        let existed = dest.exists();
        if existed && !overwrite {
            return StatusCode::PRECONDITION_FAILED.into_response();
        }
        if existed {
            let _ = if dest.is_dir() { fs::remove_dir_all(&dest) } else { fs::remove_file(&dest) };
        }
        let ok = if is_move {
            self.locks.remove(rel);
            fs::rename(src, &dest).is_ok()
        } else {
            let depth0 = headers.get("depth").and_then(|v| v.to_str().ok()).map(|s| s.trim() == "0").unwrap_or(false);
            copy_recursive(src, &dest, depth0).is_ok()
        };
        if !ok {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        if existed { StatusCode::NO_CONTENT.into_response() } else { StatusCode::CREATED.into_response() }
    }

    async fn handle_lock(&self, rel: &str, target: &Path, headers: &HeaderMap, body: Body) -> Response {
        let timeout_secs = headers
            .get("timeout")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split("Second-").nth(1))
            .and_then(|n| n.split(',').next())
            .and_then(|n| n.trim().parse::<u64>().ok())
            .unwrap_or(3600)
            .clamp(60, 86_400);
        let depth = headers.get("depth").and_then(|v| v.to_str().ok()).unwrap_or("0").to_string();
        let body_bytes = axum::body::to_bytes(body, 64 * 1024).await.unwrap_or_default();

        let (status, lock) = if body_bytes.is_empty() {
            if let Some(mut existing) = self.locks.get_mut(rel) {
                existing.timeout_secs = timeout_secs;
                existing.expires_at = Instant::now() + Duration::from_secs(timeout_secs);
                (StatusCode::OK, existing.clone())
            } else {
                return StatusCode::PRECONDITION_FAILED.into_response();
            }
        } else {
            let mut created = false;
            if !target.exists() {
                if let Some(p) = target.parent() { let _ = fs::create_dir_all(p); }
                if fs::write(target, b"").is_ok() { created = true; }
            }
            let lock = DavLock {
                token: format!("opaquelocktoken:{}", Uuid::new_v4()),
                owner: "legado".into(),
                depth,
                timeout_secs,
                expires_at: Instant::now() + Duration::from_secs(timeout_secs),
            };
            self.locks.insert(rel.to_string(), lock.clone());
            (if created { StatusCode::CREATED } else { StatusCode::OK }, lock)
        };

        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:prop xmlns:D=\"DAV:\"><D:lockdiscovery>{}</D:lockdiscovery></D:prop>",
            render_activelock(&lock)
        );
        Response::builder()
            .status(status)
            .header(CONTENT_TYPE, "application/xml; charset=UTF-8")
            .header("Lock-Token", format!("<{}>", lock.token))
            .body(Body::from(xml))
            .unwrap()
    }

    fn handle_unlock(&self, rel: &str, headers: &HeaderMap) -> Response {
        let token = headers
            .get("lock-token")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().trim_matches(|c| c == '<' || c == '>'))
            .unwrap_or("");
        if let Some(existing) = self.locks.get(rel) {
            if existing.token == token {
                drop(existing);
                self.locks.remove(rel);
                return StatusCode::NO_CONTENT.into_response();
            }
        }
        StatusCode::CONFLICT.into_response()
    }
}

fn render_activelock(l: &DavLock) -> String {
    format!(
        "<D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope><D:depth>{}</D:depth><D:owner>{}</D:owner><D:timeout>Second-{}</D:timeout><D:locktoken><D:href>{}</D:href></D:locktoken></D:activelock>",
        escape_attribute(&l.depth),
        escape_attribute(&l.owner),
        l.timeout_secs,
        escape_attribute(&l.token)
    )
}

fn dav_href(rel: &str, is_dir: bool) -> String {
    if rel.is_empty() {
        return "/webdav/".to_string();
    }
    let encoded = rel
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|seg| utf8_percent_encode(seg, NON_ALPHANUMERIC).to_string())
        .collect::<Vec<_>>()
        .join("/");
    if is_dir { format!("/webdav/{encoded}/") } else { format!("/webdav/{encoded}") }
}

fn copy_recursive(src: &Path, dest: &Path, depth_zero: bool) -> std::io::Result<()> {
    if src.is_dir() {
        fs::create_dir_all(dest)?;
        if !depth_zero {
            for e in fs::read_dir(src)? {
                let e = e?;
                copy_recursive(&e.path(), &dest.join(e.file_name()), false)?;
            }
        }
    } else {
        fs::copy(src, dest)?;
    }
    Ok(())
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => { out.pop(); }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
