use crate::atomic_store::sha256_str;
use crate::db::{now_ms, Database};
use crate::models::{
    HttpTts, ImportResponse, NetworkImportPreviewItem, NetworkImportPreviewResponse,
    OnlineImportResponse, SourceSubscription,
};
use crate::network_security;
use crate::source_codec;
use dashmap::DashMap;
use futures::StreamExt;
use rand::RngCore;
use reqwest::header::HeaderValue;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const MAX_IMPORT_BYTES: usize = 8 * 1024 * 1024;
const MAX_TICKETS: usize = 8;
const TICKET_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone)]
pub struct NetworkImportError {
    pub code: &'static str,
    pub message: String,
}

impl NetworkImportError {
    pub fn new(code: &'static str, msg: impl Into<String>) -> Self {
        Self { code, message: msg.into() }
    }
}

struct PreparedItem {
    index: i32,
    payload: Option<String>,
    target_id: Option<String>,
    preview: NetworkImportPreviewItem,
}

struct CachedPreview {
    created_at: Instant,
    expires_at: Instant,
    items: Vec<PreparedItem>,
}

#[derive(Clone)]
pub struct NetworkImportService {
    pub db: Database,
    pub client: reqwest::Client,
    tickets: Arc<DashMap<String, CachedPreview>>,
    sub_lock: Arc<Mutex<()>>,
}

impl NetworkImportService {
    pub fn new(db: Database) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("import client");
        Self {
            db,
            client,
            tickets: Arc::new(DashMap::new()),
            sub_lock: Arc::new(Mutex::new(())),
        }
    }

    pub async fn fetch_text(&self, raw_url: &str) -> Result<String, NetworkImportError> {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Err(NetworkImportError::new("import_url_required", "请填写书源地址"));
        }
        let mut cur = network_security::resolve_and_validate_safe_http_target(trimmed, "导入")
            .map_err(|e| {
                let code = if e.contains("内网") || e.contains("本机") {
                    "import_target_blocked"
                } else {
                    "import_url_scheme"
                };
                NetworkImportError::new(code, e)
            })?;

        for _ in 0..=3 {
            let resp = self
                .client
                .get(cur.clone())
                .header(reqwest::header::USER_AGENT, HeaderValue::from_static("LegadoServer/0.1"))
                .header(reqwest::header::ACCEPT, HeaderValue::from_static("application/json,text/plain,*/*"))
                .send()
                .await
                .map_err(|e| NetworkImportError::new("import_upstream_failed", format!("拉取失败: {e}")))?;

            if resp.status().is_redirection() {
                if let Some(loc) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()) {
                    let next = cur
                        .join(&crate::url_encoding::encode_illegal_url_chars(loc.trim()))
                        .map_err(|e| NetworkImportError::new("import_url_scheme", e.to_string()))?;
                    network_security::validate_safe_http_url(&next, "导入")
                        .map_err(|e| NetworkImportError::new("import_target_blocked", e))?;
                    cur = next;
                    continue;
                }
            }
            if !resp.status().is_success() {
                return Err(NetworkImportError::new(
                    "import_upstream_failed",
                    format!("上游返回 HTTP {}", resp.status().as_u16()),
                ));
            }
            let mut buf = Vec::new();
            let mut stream = resp.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let c = chunk.map_err(|e| NetworkImportError::new("import_upstream_failed", e.to_string()))?;
                if buf.len() + c.len() > MAX_IMPORT_BYTES {
                    return Err(NetworkImportError::new("import_payload_too_large", "书源文件超出 8 MiB 大小上限"));
                }
                buf.extend_from_slice(&c);
            }
            return Ok(String::from_utf8_lossy(&buf).into_owned());
        }
        Err(NetworkImportError::new("import_upstream_failed", "重定向次数超过上限"))
    }

    pub async fn preview_url(&self, url: &str) -> Result<NetworkImportPreviewResponse, NetworkImportError> {
        let body = self.fetch_text(url).await?;
        self.build_preview(url, &body)
    }

    pub fn preview_local(&self, content: &str, label: &str) -> Result<NetworkImportPreviewResponse, NetworkImportError> {
        if content.trim().is_empty() {
            return Err(NetworkImportError::new("import_content_empty", "导入内容不能为空"));
        }
        if content.len() > MAX_IMPORT_BYTES {
            return Err(NetworkImportError::new("import_too_large", "导入内容超出 8 MiB 上限"));
        }
        let lbl = if label.trim().is_empty() { "local" } else { label.trim() };
        self.build_preview(lbl, content)
    }

    fn build_preview(&self, source_label: &str, body: &str) -> Result<NetworkImportPreviewResponse, NetworkImportError> {
        let raw_items = source_codec::parse_source_list(body)
            .map_err(|e| NetworkImportError::new("import_content_invalid", e))?;
        if raw_items.is_empty() {
            return Err(NetworkImportError::new("import_empty", "未解析出任何书源"));
        }

        let existing = self.db.list_sources(None).unwrap_or_default();
        let mut by_id: HashMap<String, String> = HashMap::new();
        let mut by_name: HashMap<String, String> = HashMap::new();
        for s in existing {
            by_id.insert(s.id.to_lowercase(), s.id.clone());
            by_name.entry(s.name.to_lowercase()).or_insert(s.id);
        }

        let mut prepared = Vec::with_capacity(raw_items.len());
        let mut new_count = 0i32;
        let mut update_count = 0i32;
        let mut invalid_count = 0i32;

        for (i, raw) in raw_items.into_iter().enumerate() {
            let idx = i as i32;
            match source_codec::parse_source(&raw, false) {
                Err(err) => {
                    invalid_count += 1;
                    let fallback_name = serde_json::from_str::<Value>(&raw)
                        .ok()
                        .and_then(|v| {
                            ["bookSourceName", "sourceName", "name"]
                                .iter()
                                .find_map(|k| v.get(*k).and_then(Value::as_str).map(String::from))
                        })
                        .unwrap_or_else(|| format!("第 {} 项", i + 1));
                    prepared.push(PreparedItem {
                        index: idx,
                        payload: None,
                        target_id: None,
                        preview: NetworkImportPreviewItem {
                            index: idx,
                            name: fallback_name,
                            url: String::new(),
                            status: "invalid".into(),
                            reason: Some(err),
                        },
                    });
                }
                Ok(parsed) => {
                    let matched_id = by_id
                        .get(&parsed.id.to_lowercase())
                        .or_else(|| by_name.get(&parsed.name.to_lowercase()))
                        .cloned();
                    let (status, target_id, final_payload) = match matched_id {
                        Some(mid) => {
                            update_count += 1;
                            let pl = if mid != parsed.id {
                                source_codec::rewrite_source_url_in_payload(&parsed.payload, &mid)
                            } else {
                                parsed.payload
                            };
                            ("update".to_string(), mid, pl)
                        }
                        None => {
                            new_count += 1;
                            ("new".to_string(), parsed.id.clone(), parsed.payload)
                        }
                    };
                    prepared.push(PreparedItem {
                        index: idx,
                        payload: Some(final_payload),
                        target_id: Some(target_id),
                        preview: NetworkImportPreviewItem {
                            index: idx,
                            name: parsed.name,
                            url: parsed.url,
                            status,
                            reason: None,
                        },
                    });
                }
            }
        }

        // Evict expired & oldest if over MAX_TICKETS
        let now = Instant::now();
        self.tickets.retain(|_, v| v.expires_at > now);
        while self.tickets.len() >= MAX_TICKETS {
            if let Some(oldest_key) = self
                .tickets
                .iter()
                .min_by_key(|e| e.value().created_at)
                .map(|e| e.key().clone())
            {
                self.tickets.remove(&oldest_key);
            } else {
                break;
            }
        }

        let mut rnd = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut rnd);
        let token = hex::encode(rnd);
        let preview_items: Vec<NetworkImportPreviewItem> = prepared.iter().map(|p| p.preview.clone()).collect();
        let total = preview_items.len() as i32;
        self.tickets.insert(
            token.clone(),
            CachedPreview {
                created_at: now,
                expires_at: now + TICKET_TTL,
                items: prepared,
            },
        );

        Ok(NetworkImportPreviewResponse {
            token,
            url: source_label.to_string(),
            total,
            new_count,
            update_count,
            invalid_count,
            sources: preview_items,
        })
    }

    pub fn commit(&self, token: &str, selected: &[i32], group: Option<&str>) -> Result<ImportResponse, NetworkImportError> {
        let now = Instant::now();
        self.tickets.retain(|_, v| v.expires_at > now);
        let Some((_, ticket)) = self.tickets.remove(token) else {
            return Err(NetworkImportError::new("import_ticket_expired", "预览已过期，请重新拉取"));
        };
        let sel_set: std::collections::HashSet<i32> = selected.iter().copied().collect();
        let mut payloads = Vec::new();
        let mut target_ids = Vec::new();
        for item in ticket.items {
            if sel_set.contains(&item.index) {
                if let (Some(pl), Some(tid)) = (item.payload, item.target_id) {
                    payloads.push(pl);
                    target_ids.push(tid);
                }
            }
        }
        if payloads.is_empty() {
            return Err(NetworkImportError::new("import_selection_empty", "没有选中任何可导入的书源"));
        }
        let resp = self
            .db
            .import_sources(&payloads, true, false)
            .map_err(|e| NetworkImportError::new("import_upstream_failed", e.to_string()))?;
        if let Some(g) = group.map(str::trim).filter(|s| !s.is_empty()) {
            let _ = self.db.batch_update_sources(&target_ids, "set_group", Some(g));
        }
        Ok(resp)
    }

    // ==================== Online Import ====================

    pub async fn online_import(
        &self,
        url: &str,
        explicit_kind: Option<&str>,
        dry_run: bool,
    ) -> Result<OnlineImportResponse, NetworkImportError> {
        let body = self.fetch_text(url).await?;
        let kind = match explicit_kind.map(str::trim).filter(|s| matches!(*s, "bookSource" | "rssSource" | "replaceRule" | "httpTts")) {
            Some(k) => k,
            None => source_codec::detect_kind(&body)
                .ok_or_else(|| NetworkImportError::new("import_kind_unknown", "无法识别导入内容类型"))?,
        };
        let items = source_codec::parse_source_list(&body)
            .map_err(|e| NetworkImportError::new("import_content_invalid", e))?;
        let names: Vec<String> = items
            .iter()
            .take(8)
            .filter_map(|raw| {
                let v: Value = serde_json::from_str(raw).ok()?;
                ["bookSourceName", "sourceName", "name", "pattern"]
                    .iter()
                    .find_map(|k| v.get(*k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from))
            })
            .collect();
        let total = items.len() as i32;
        if dry_run {
            return Ok(OnlineImportResponse {
                kind: kind.to_string(),
                total,
                names,
                ..Default::default()
            });
        }
        if kind == "bookSource" {
            return Err(NetworkImportError::new("import_use_preview", "书源请通过预览确认通道导入"));
        }
        let r = self.import_body_by_kind(kind, &body)?;
        Ok(OnlineImportResponse {
            kind: kind.to_string(),
            total,
            names,
            imported: r.imported,
            updated: r.updated,
            skipped: r.skipped,
            errors: r.errors,
        })
    }

    pub fn import_body_by_kind(&self, kind: &str, body: &str) -> Result<ImportResponse, NetworkImportError> {
        match kind {
            "bookSource" => {
                let items = source_codec::parse_source_list(body)
                    .map_err(|e| NetworkImportError::new("import_content_invalid", e))?;
                self.db
                    .import_sources(&items, true, false)
                    .map_err(|e| NetworkImportError::new("import_upstream_failed", e.to_string()))
            }
            "rssSource" => {
                let items = source_codec::parse_source_list(body)
                    .map_err(|e| NetworkImportError::new("import_content_invalid", e))?;
                self.db
                    .import_rss_sources(&items)
                    .map_err(|e| NetworkImportError::new("import_upstream_failed", e.to_string()))
            }
            "replaceRule" => {
                let rules = source_codec::parse_replace_rules_json(body)
                    .map_err(|e| NetworkImportError::new("import_content_invalid", e))?;
                let r = self
                    .db
                    .import_replace_rules(&rules)
                    .map_err(|e| NetworkImportError::new("import_upstream_failed", e.to_string()))?;
                Ok(ImportResponse {
                    imported: r.imported,
                    updated: r.updated,
                    skipped: r.skipped,
                    errors: vec![],
                    source_groups: 0,
                })
            }
            "httpTts" => {
                let items = source_codec::parse_source_list(body)
                    .map_err(|e| NetworkImportError::new("import_content_invalid", e))?;
                let list: Vec<HttpTts> = items
                    .into_iter()
                    .filter_map(|s| serde_json::from_str::<HttpTts>(&s).ok())
                    .collect();
                let r = self
                    .db
                    .import_http_tts(&list)
                    .map_err(|e| NetworkImportError::new("import_upstream_failed", e.to_string()))?;
                Ok(ImportResponse {
                    imported: r.imported,
                    updated: 0,
                    skipped: r.failed,
                    errors: vec![],
                    source_groups: 0,
                })
            }
            _ => Err(NetworkImportError::new("import_kind_unknown", "未知导入类型")),
        }
    }

    // ==================== Subscription Scheduler ====================

    pub async fn update_subscription(&self, sub: &SourceSubscription) -> Result<ImportResponse, String> {
        let _guard = self.sub_lock.lock().await;
        self.update_subscription_inner(sub).await
    }

    async fn update_subscription_inner(&self, sub: &SourceSubscription) -> Result<ImportResponse, String> {
        let expected_kind = match sub.sub_type {
            1 => "rssSource",
            2 => "replaceRule",
            _ => "bookSource",
        };
        let body = match self.fetch_text(&sub.url).await {
            Ok(b) => b,
            Err(e) => {
                let _ = self.db.record_subscription_failure(sub.id, &e.message);
                return Err(e.message);
            }
        };
        if let Some(detected) = source_codec::detect_kind(&body) {
            if detected != expected_kind {
                let msg = format!("订阅类型不匹配：预期 {expected_kind}，实际 {detected}");
                let _ = self.db.record_subscription_failure(sub.id, &msg);
                return Err(msg);
            }
        }
        match self.import_body_by_kind(expected_kind, &body) {
            Ok(resp) => {
                let hash = sha256_str(&body);
                let _ = self.db.record_subscription_success(sub.id, resp.imported + resp.updated, Some(&hash));
                Ok(resp)
            }
            Err(e) => {
                let _ = self.db.record_subscription_failure(sub.id, &e.message);
                Err(e.message)
            }
        }
    }

    pub async fn update_all_subscriptions(&self) -> Vec<(i64, Result<ImportResponse, String>)> {
        let _guard = self.sub_lock.lock().await;
        let subs = self.db.list_subscriptions(true).unwrap_or_default();
        let mut results = Vec::new();
        for s in subs {
            let r = self.update_subscription_inner(&s).await;
            results.push((s.id, r));
        }
        results
    }

    pub fn spawn_subscription_scheduler(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(10 * 60));
            interval.tick().await;
            loop {
                interval.tick().await;
                let now = now_ms();
                let subs = this.db.list_subscriptions(true).unwrap_or_default();
                for sub in subs {
                    if sub.auto_update && sub.update_interval > 0 {
                        let last = sub.last_attempt_at.unwrap_or(0);
                        if now - last >= (sub.update_interval as i64) * 3_600_000 {
                            let _ = this.update_subscription(&sub).await;
                        }
                    }
                }
            }
        });
    }
}
