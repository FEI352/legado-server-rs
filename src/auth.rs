use crate::db::Database;
use crate::i18n::api_error_response;
use crate::models::{LoginRequest, LoginResponse, SessionResponse, UserSession};
use axum::extract::{ConnectInfo, FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::header::{AUTHORIZATION, COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use dashmap::DashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const COOKIE_NAME: &str = "legado_session";
pub const CSRF_HEADER: &str = "X-CSRF-Token";
const BASIC_AUTH_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_CACHED_BASIC: usize = 32;

struct Attempt {
    count: u32,
    until: Option<Instant>,
}

pub const PROXY_EMAIL_HEADER: &str = "X-Legado-Proxy-Email";
pub const PROXY_SECRET_HEADER: &str = "X-Legado-Proxy-Secret";

#[derive(Clone)]
pub struct AuthService {
    pub db: Database,
    pub secure_cookies: bool,
    pub trusted_proxy_secret: Option<String>,
    attempts: Arc<DashMap<String, Attempt>>,
    basic_cache: Arc<DashMap<String, Instant>>,
}

impl AuthService {
    pub fn new(db: Database, secure_cookies: bool) -> Self {
        Self {
            db,
            secure_cookies,
            trusted_proxy_secret: None,
            attempts: Arc::new(DashMap::new()),
            basic_cache: Arc::new(DashMap::new()),
        }
    }

    pub fn with_trusted_proxy_secret(mut self, secret: Option<String>) -> Self {
        self.trusted_proxy_secret = secret.filter(|s| !s.trim().is_empty());
        self
    }

    pub fn trusted_proxy_user(&self, headers: &HeaderMap) -> Option<String> {
        let expected = self.trusted_proxy_secret.as_deref()?;
        let provided = headers
            .get(PROXY_SECRET_HEADER)
            .and_then(|v| v.to_str().ok())?;
        if !const_time_eq(expected.as_bytes(), provided.as_bytes()) {
            return None;
        }
        let email = headers
            .get(PROXY_EMAIL_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        Some(email.to_string())
    }

    pub fn extract_session_id(headers: &HeaderMap) -> Option<String> {
        for raw in headers.get_all(COOKIE).iter().filter_map(|v| v.to_str().ok()) {
            for part in raw.split(';') {
                let (k, v) = part.trim().split_once('=')?;
                if k.trim() == COOKIE_NAME {
                    let val = v.trim();
                    if val.is_empty() {
                        continue;
                    }
                    // Support both direct `<id>` and Ktor reflection cookie `id=%23s<id>` or `id=<id>`
                    let decoded = percent_encoding::percent_decode_str(val)
                        .decode_utf8_lossy()
                        .to_string();
                    if let Some(rest) = decoded.strip_prefix("id=#s") {
                        return Some(rest.to_string());
                    }
                    if let Some(rest) = decoded.strip_prefix("id=") {
                        return Some(rest.to_string());
                    }
                    return Some(decoded);
                }
            }
        }
        None
    }

    pub fn build_session_cookie(&self, session_id: &str) -> HeaderValue {
        let mut c = format!("{COOKIE_NAME}={session_id}; Path=/; HttpOnly; SameSite=Strict");
        if self.secure_cookies {
            c.push_str("; Secure");
        }
        HeaderValue::from_str(&c).unwrap()
    }

    pub fn build_clear_cookie(&self) -> HeaderValue {
        let mut c = format!("{COOKIE_NAME}=; Path=/; HttpOnly; Max-Age=0; SameSite=Strict");
        if self.secure_cookies {
            c.push_str("; Secure");
        }
        HeaderValue::from_str(&c).unwrap()
    }

    pub fn require_session(&self, headers: &HeaderMap, csrf_required: bool) -> Result<UserSession, Response> {
        if let Some(sid) = Self::extract_session_id(headers) {
            if let Some(expected_csrf) = self.db.csrf_for(&sid).ok().flatten() {
                if csrf_required {
                    let provided = headers
                        .get(CSRF_HEADER)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if provided != expected_csrf {
                        if self.trusted_proxy_user(headers).is_some() && is_same_origin_request(headers) {
                            return Ok(UserSession { id: sid });
                        }
                        return Err(api_error_response(
                            StatusCode::FORBIDDEN,
                            "csrf_invalid",
                            "请求验证失败",
                            headers,
                        ));
                    }
                }
                return Ok(UserSession { id: sid });
            }
        }
        if self.trusted_proxy_user(headers).is_some() {
            if csrf_required {
                let provided = headers
                    .get(CSRF_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let csrf_ok = (!provided.is_empty() && self.db.has_valid_csrf_token(provided).unwrap_or(false))
                    || is_same_origin_request(headers);
                if !csrf_ok {
                    return Err(api_error_response(
                        StatusCode::FORBIDDEN,
                        "csrf_invalid",
                        "请求验证失败",
                        headers,
                    ));
                }
            }
            return Ok(UserSession {
                id: "trusted-proxy".into(),
            });
        }
        Err(self.unauth_response(headers))
    }

    fn unauth_response(&self, headers: &HeaderMap) -> Response {
        let mut resp = api_error_response(StatusCode::UNAUTHORIZED, "unauthenticated", "请先登录", headers);
        resp.headers_mut().append(SET_COOKIE, self.build_clear_cookie());
        resp
    }

    pub fn has_websocket_session(&self, headers: &HeaderMap, csrf_token: Option<&str>) -> bool {
        if self.trusted_proxy_user(headers).is_some() {
            return true;
        }
        let Some(tok) = csrf_token.filter(|s| !s.trim().is_empty()) else {
            return false;
        };
        if let Some(sid) = Self::extract_session_id(headers) {
            if self.db.csrf_for(&sid).ok().flatten().as_deref() == Some(tok) {
                return true;
            }
        }
        self.db.has_valid_csrf_token(tok).unwrap_or(false)
    }

    pub fn verify_basic_authorization(&self, headers: &HeaderMap) -> bool {
        let Some(header) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let Some(b64) = header
            .strip_prefix("Basic ")
            .or_else(|| header.strip_prefix("basic "))
            .or_else(|| {
                if header.len() >= 6 && header[..6].eq_ignore_ascii_case("basic ") {
                    Some(&header[6..])
                } else {
                    None
                }
            })
        else {
            return false;
        };
        if let Some(until) = self.basic_cache.get(header) {
            if *until > Instant::now() {
                return true;
            }
        }
        let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
            return false;
        };
        let Ok(text) = String::from_utf8(decoded) else {
            return false;
        };
        let Some((_, pw)) = text.split_once(':') else {
            return false;
        };
        if pw.is_empty() || !self.db.verify_password(pw).unwrap_or(false) {
            self.basic_cache.remove(header);
            return false;
        }
        if self.basic_cache.len() >= MAX_CACHED_BASIC {
            self.basic_cache.clear();
        }
        self.basic_cache
            .insert(header.to_string(), Instant::now() + BASIC_AUTH_TTL);
        true
    }

    pub fn require_webdav_auth(&self, headers: &HeaderMap, is_write: bool) -> Result<(), Response> {
        if self.verify_basic_authorization(headers) {
            return Ok(());
        }
        self.require_session(headers, is_write).map(|_| ()).map_err(|_| {
            let mut resp = (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
            resp.headers_mut().insert(
                axum::http::header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Basic realm=\"Legado WebDAV\""),
            );
            resp
        })
    }

    pub fn can_attempt(&self, host: &str) -> bool {
        if let Some(a) = self.attempts.get(host) {
            if let Some(until) = a.until {
                if until > Instant::now() {
                    return false;
                }
            }
        }
        true
    }

    pub fn record_failure(&self, host: &str) {
        let mut entry = self.attempts.entry(host.to_string()).or_insert(Attempt {
            count: 0,
            until: None,
        });
        entry.count += 1;
        if entry.count >= 5 {
            entry.until = Some(Instant::now() + Duration::from_secs(60));
        }
    }

    pub fn record_success(&self, host: &str) {
        self.attempts.remove(host);
    }
}

pub fn auth_router(auth: AuthService) -> Router {
    Router::new()
        .route("/api/auth/session", get(get_session))
        .route("/api/auth/login", post(post_login))
        .route("/api/auth/logout", post(post_logout))
        .with_state(auth)
}

async fn get_session(State(auth): State<AuthService>, headers: HeaderMap) -> Response {
    if let Some(csrf) = AuthService::extract_session_id(&headers)
        .and_then(|sid| auth.db.csrf_for(&sid).ok().flatten())
    {
        return Json(SessionResponse {
            authenticated: true,
            csrf_token: Some(csrf),
        })
        .into_response();
    }
    if auth.trusted_proxy_user(&headers).is_some() {
        if let Ok((session, csrf)) = auth.db.create_session() {
            let mut resp = Json(SessionResponse {
                authenticated: true,
                csrf_token: Some(csrf),
            })
            .into_response();
            resp.headers_mut()
                .append(SET_COOKIE, auth.build_session_cookie(&session.id));
            return resp;
        }
    }
    Json(SessionResponse {
        authenticated: false,
        csrf_token: None,
    })
    .into_response()
}

struct PeerIp(String);

impl<S: Send + Sync> FromRequestParts<S> for PeerIp {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let ip = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(a)| a.ip().to_string())
            .or_else(|| {
                parts
                    .headers
                    .get("x-forwarded-for")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.split(',').next())
                    .map(|s| s.trim().to_string())
            })
            .unwrap_or_else(|| "unknown".to_string());
        Ok(PeerIp(ip))
    }
}

async fn post_login(
    State(auth): State<AuthService>,
    headers: HeaderMap,
    PeerIp(remote): PeerIp,
    Json(req): Json<LoginRequest>,
) -> Response {

    if !auth.can_attempt(&remote) {
        return api_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "请稍后再试",
            &headers,
        );
    }
    if !auth.db.verify_password(&req.password).unwrap_or(false) {
        auth.record_failure(&remote);
        tracing::warn!("authentication failed from {}", remote);
        return api_error_response(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "密码不正确",
            &headers,
        );
    }
    auth.record_success(&remote);
    match auth.db.create_session() {
        Ok((session, csrf)) => {
            tracing::info!("authentication succeeded from {}", remote);
            let mut resp = Json(LoginResponse { csrf_token: csrf }).into_response();
            resp.headers_mut()
                .append(SET_COOKIE, auth.build_session_cookie(&session.id));
            resp
        }
        Err(e) => {
            tracing::error!("create_session failed: {}", e);
            api_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "服务器内部错误",
                &headers,
            )
        }
    }
}

async fn post_logout(State(auth): State<AuthService>, headers: HeaderMap) -> Response {
    let session = match auth.require_session(&headers, true) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let _ = auth.db.delete_session(&session.id);
    let mut resp = StatusCode::NO_CONTENT.into_response();
    resp.headers_mut()
        .append(SET_COOKIE, auth.build_clear_cookie());
    resp
}

fn const_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_same_origin_request(headers: &HeaderMap) -> bool {
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        let low = sfs.trim().to_ascii_lowercase();
        if low == "same-origin" || low == "none" {
            return true;
        }
        if low == "cross-site" {
            return false;
        }
    }
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .map(|h| h.split(':').next().unwrap_or(h).trim().to_ascii_lowercase())
        .unwrap_or_default();
    if host.is_empty() {
        return false;
    }
    for hname in ["origin", "referer"] {
        if let Some(val) = headers.get(hname).and_then(|v| v.to_str().ok()) {
            if let Ok(u) = url::Url::parse(val.trim()) {
                if let Some(uh) = u.host_str() {
                    return uh.eq_ignore_ascii_case(&host);
                }
            }
        }
    }
    false
}
