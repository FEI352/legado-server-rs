use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;

pub const SOURCE_GROUP_UNGROUPED: &str = "__ungrouped__";
pub const CUSTOM_VARIABLE_KEY: &str = "custom";

fn default_true() -> bool { true }
fn default_f32_one() -> f32 { 1.0 }
fn default_f32_neg_one() -> f32 { -1.0 }
fn default_auto() -> String { "auto".to_string() }
fn default_text_type() -> String { "text".to_string() }
fn default_test_keyword() -> String { "测试".to_string() }
fn default_shelf_mode() -> String { "shelf".to_string() }
fn default_legado_dir() -> String { "legado".to_string() }
fn default_web_device() -> String { "web".to_string() }
fn default_0300() -> String { "03:00".to_string() }
fn default_one_f64() -> f64 { 1.0 }
fn default_one_i32() -> i32 { 1 }
fn default_idle() -> String { "idle".to_string() }
fn default_novel() -> String { "novel".to_string() }
fn default_pending() -> String { "pending".to_string() }
fn default_edge() -> String { "edge".to_string() }
fn default_xiaoxiao() -> String { "zh-CN-XiaoxiaoNeural".to_string() }
fn default_neg_one() -> i32 { -1 }
fn default_3000() -> i64 { 3000 }
fn default_5000() -> i64 { 5000 }
fn default_tts_test_text() -> String { "欢迎使用开源阅读自定义朗读".to_string() }

// ==================== Auth ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginRequest {
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginResponse {
    pub csrf_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionResponse {
    pub authenticated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub csrf_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserSession {
    pub id: String,
}

// ==================== Sources & Login ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSummary {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub enabled: bool,
    pub is_js_source: bool,
    #[serde(default)]
    pub has_login: bool,
    #[serde(default)]
    pub logged_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_updated_at: Option<i64>,
    #[serde(default)]
    pub cookie_count: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_expired: Option<bool>,
    pub updated_at: i64,
    pub version: i64,
}

#[allow(non_snake_case)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlexChildStyle {
    #[serde(default)]
    pub layout_flexGrow: f32,
    #[serde(default = "default_f32_one")]
    pub layout_flexShrink: f32,
    #[serde(default = "default_auto")]
    pub layout_alignSelf: String,
    #[serde(default = "default_f32_neg_one")]
    pub layout_flexBasisPercent: f32,
    #[serde(default)]
    pub layout_wrapBefore: bool,
    #[serde(default = "default_auto")]
    pub layout_justifySelf: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceLoginUiItem {
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_text_type", rename = "type")]
    pub item_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chars: Option<Vec<Option<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<FlexChildStyle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub countdown: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceLoginUiResponse {
    pub source_id: String,
    pub source_name: String,
    pub has_login: bool,
    pub login_ui: Vec<SourceLoginUiItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_url: Option<String>,
    #[serde(default)]
    pub login_info: HashMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_header: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_variable: Option<String>,
    #[serde(default)]
    pub logged_in: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_updated_at: Option<i64>,
    #[serde(default)]
    pub cookie_count: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_expired: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceLoginInfoUpdateRequest {
    #[serde(default)]
    pub login_info: HashMap<String, String>,
    pub login_header: Option<String>,
    pub source_variable: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceLoginActionRequest {
    pub action: String,
    #[serde(default)]
    pub login_data: HashMap<String, String>,
    #[serde(default)]
    pub is_long_click: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceLoginActionResult {
    pub success: bool,
    #[serde(default)]
    pub toast_messages: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_login_info: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_login_header: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_variable: Option<String>,
    #[serde(default)]
    pub re_render_ui: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceLoginCheckResult {
    pub logged_in: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default)]
    pub cookie_count: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_updated_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_expired: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceLoginHeaderUpdateRequest {
    pub login_header: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceLoginCookieUpdateRequest {
    pub cookie: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceLoginCookieResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default)]
    pub count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBrowserSessionResponse {
    pub token: String,
    pub start_url: String,
    pub expires_in_seconds: i32,
    #[serde(default)]
    pub inline_only: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBrowserSessionRequest {
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBrowserInlineRequest {
    pub token: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBrowserInlineResponse {
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBrowserCookieResponse {
    pub count: i32,
    pub domains: Vec<String>,
    pub cookies: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBrowserResultRequest {
    pub token: String,
    pub settings: Map<String, Value>,
    #[serde(default)]
    pub result_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBrowserResultResponse {
    pub saved: bool,
    #[serde(default)]
    pub keys: i32,
}

#[derive(Debug, Clone, Default)]
pub struct SourceLoginStateRecord {
    pub source_id: String,
    pub login_info: HashMap<String, String>,
    pub login_header: Option<String>,
    pub source_variable: Option<String>,
    pub source_kv: HashMap<String, String>,
    pub cookie_jar: HashMap<String, String>,
    pub login_expired: bool,
    pub login_checked_at: Option<i64>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceRecord {
    pub id: String,
    pub json: String,
    pub version: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceWriteRequest {
    pub json: String,
    pub version: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRequest {
    pub sources: Vec<String>,
    #[serde(default = "default_true")]
    pub overwrite: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResponse {
    pub imported: i32,
    #[serde(default)]
    pub updated: i32,
    pub skipped: i32,
    pub errors: Vec<String>,
    #[serde(default)]
    pub source_groups: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkImportPreviewRequest {
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkImportPreviewItem {
    pub index: i32,
    pub name: String,
    pub url: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkImportPreviewResponse {
    pub token: String,
    pub url: String,
    pub total: i32,
    pub new_count: i32,
    pub update_count: i32,
    pub invalid_count: i32,
    pub sources: Vec<NetworkImportPreviewItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkImportCommitRequest {
    pub token: String,
    pub selected: Vec<i32>,
    pub group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalSourcePreviewRequest {
    pub content: String,
    #[serde(default)]
    pub label: String,
}

// ==================== Subscriptions & RSS ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionWriteRequest {
    pub url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub name: String,
    #[serde(default, rename = "type")]
    pub sub_type: i32,
    #[serde(default)]
    pub auto_update: bool,
    #[serde(default)]
    pub update_interval: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionSyncedRequest {
    #[serde(default)]
    pub imported: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RssSourceSummary {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub single_url: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_url: Option<String>,
    #[serde(default)]
    pub custom_order: i32,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RssSourceImportRequest {
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RssSourceWriteRequest {
    pub id: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineImportRequest {
    pub url: String,
    pub kind: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineImportResponse {
    pub kind: String,
    pub total: i32,
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub imported: i32,
    #[serde(default)]
    pub updated: i32,
    #[serde(default)]
    pub skipped: i32,
    #[serde(default)]
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSubscription {
    pub id: i64,
    pub url: String,
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_attempt_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_imported: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default, rename = "type")]
    pub sub_type: i32,
    #[serde(default)]
    pub auto_update: bool,
    #[serde(default)]
    pub update_interval: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidateResponse {
    pub valid: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugRequest {
    #[serde(default = "default_test_keyword")]
    pub keyword: String,
}

// ==================== Search & Book Details ====================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchRequest {
    #[serde(default)]
    pub keyword: String,
    #[serde(default)]
    pub query: String,
    pub source_ids: Option<Vec<String>>,
    #[serde(default)]
    pub groups: Vec<String>,
    pub group: Option<String>,
}

impl SearchRequest {
    pub fn effective_keyword(&self) -> &str {
        if !self.keyword.trim().is_empty() {
            &self.keyword
        } else {
            &self.query
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalSearchRequest {
    #[serde(default = "default_shelf_mode")]
    pub mode: String,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub limit: i32,
    pub source_id: Option<String>,
    pub book_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub kind: String,
    pub source_id: String,
    pub book_url: String,
    pub book_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book_author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter_index: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub items: Vec<SearchHit>,
    pub total: i32,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchStreamEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(default)]
    pub total_sources: i32,
    #[serde(default)]
    pub completed_sources: i32,
    #[serde(default)]
    pub matched_sources: i32,
    #[serde(default)]
    pub empty_sources: i32,
    #[serde(default)]
    pub failed_sources: i32,
    #[serde(default)]
    pub result_count: i32,
    #[serde(default)]
    pub results: Vec<SearchResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub source_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub book_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intro: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookRequest {
    pub source_id: String,
    pub book_url: String,
    #[serde(default, alias = "forceRefresh")]
    pub refresh: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookDetails {
    pub source_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intro: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    pub toc_url: String,
    #[serde(default)]
    pub variables: HashMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chapter {
    pub index: i32,
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentRequest {
    pub source_id: String,
    #[serde(default)]
    pub chapter_url: String,
    pub book_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChapterContent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_content: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookRecleanRequest {
    pub source_id: String,
    pub book_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookRecleanResponse {
    pub source_id: String,
    pub book_url: String,
    pub recleaned_chapters: i32,
    pub total_chapters: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverRefreshRequest {
    pub source_id: Option<String>,
    pub book_url: Option<String>,
    #[serde(default)]
    pub deep: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverRefreshResponse {
    pub total: i32,
    pub refreshed: i32,
    pub failed: i32,
    pub skipped: i32,
    #[serde(default)]
    pub resourced: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalReparseRequest {
    pub source_id: Option<String>,
    pub book_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalReparseItem {
    pub book_url: String,
    pub name: String,
    pub chapters: i32,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalReparseResponse {
    pub total: i32,
    pub reparsed: i32,
    pub skipped: i32,
    pub failed: i32,
    pub chapters: i32,
    #[serde(default)]
    pub items: Vec<LocalReparseItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchBookRecleanRequest {
    pub books: Vec<BookRecleanRequest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchBookRecleanResponse {
    pub total_recleaned: i32,
    pub results: Vec<BookRecleanResponse>,
}

// ==================== Progress, Backup, AutoCache ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadingProgress {
    pub source_id: String,
    pub book_url: String,
    pub chapter_url: String,
    pub chapter_index: i32,
    #[serde(default)]
    pub scroll_position: f64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressSyncSettings {
    pub directory_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory_path: Option<String>,
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub file_count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressSyncSettingsUpdate {
    pub directory_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupExportSettings {
    #[serde(default = "default_legado_dir")]
    pub export_dir: String,
    #[serde(default = "default_web_device")]
    pub device_name: String,
    #[serde(default)]
    pub auto_export: bool,
    #[serde(default)]
    pub export_on_page_close: bool,
    #[serde(default)]
    pub export_on_book_close: bool,
    #[serde(default)]
    pub scheduled_export: bool,
    #[serde(default = "default_0300")]
    pub scheduled_time: String,
}

impl Default for BackupExportSettings {
    fn default() -> Self {
        Self {
            export_dir: default_legado_dir(),
            device_name: default_web_device(),
            auto_export: false,
            export_on_page_close: false,
            export_on_book_close: false,
            scheduled_export: false,
            scheduled_time: default_0300(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupExportSettingsUpdate {
    pub export_dir: Option<String>,
    pub device_name: Option<String>,
    pub auto_export: Option<bool>,
    pub export_on_page_close: Option<bool>,
    pub export_on_book_close: Option<bool>,
    pub scheduled_export: Option<bool>,
    pub scheduled_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoCacheSettings {
    #[serde(default)]
    pub novel_enabled: bool,
    #[serde(default = "default_one_f64")]
    pub novel_interval_hours: f64,
    #[serde(default = "default_one_i32")]
    pub novel_books_per_round: i32,
    #[serde(default)]
    pub comic_enabled: bool,
    #[serde(default = "default_one_f64")]
    pub comic_interval_hours: f64,
    #[serde(default = "default_one_i32")]
    pub comic_books_per_round: i32,
    #[serde(default)]
    pub comic_ignore_quota: bool,
    #[serde(default)]
    pub audio_enabled: bool,
    #[serde(default = "default_one_f64")]
    pub audio_interval_hours: f64,
    #[serde(default = "default_one_i32")]
    pub audio_books_per_round: i32,
    #[serde(default)]
    pub audio_ignore_quota: bool,
}

impl Default for AutoCacheSettings {
    fn default() -> Self {
        Self {
            novel_enabled: false,
            novel_interval_hours: 1.0,
            novel_books_per_round: 1,
            comic_enabled: false,
            comic_interval_hours: 1.0,
            comic_books_per_round: 1,
            comic_ignore_quota: false,
            audio_enabled: false,
            audio_interval_hours: 1.0,
            audio_books_per_round: 1,
            audio_ignore_quota: false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoCacheSettingsUpdate {
    pub novel_enabled: Option<bool>,
    pub novel_interval_hours: Option<f64>,
    pub novel_books_per_round: Option<i32>,
    pub comic_enabled: Option<bool>,
    pub comic_interval_hours: Option<f64>,
    pub comic_books_per_round: Option<i32>,
    pub comic_ignore_quota: Option<bool>,
    pub audio_enabled: Option<bool>,
    pub audio_interval_hours: Option<f64>,
    pub audio_books_per_round: Option<i32>,
    pub audio_ignore_quota: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct AutoCacheMediaRequest {
    pub source_id: String,
    pub book_url: String,
    pub from_chapter_index: i32,
    pub ahead: i32,
    pub pin: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrphanCachePurgeResponse {
    pub content_rows: i32,
    pub toc_rows: i32,
    pub chapter_index_rows: i32,
    pub total: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoCacheRunResult {
    pub novel_queued: i32,
    pub comic_queued: i32,
    pub audio_queued: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupAutoExportResult {
    pub exported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default)]
    pub size: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupExportResult {
    pub file_name: String,
    pub path: String,
    pub size: i64,
    pub books: i32,
    pub sources: i32,
    pub bookmarks: i32,
    pub groups: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressMergeRequest {
    pub source_id: String,
    pub book_url: String,
    #[serde(default)]
    pub chapters: Vec<Chapter>,
    pub book_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressMergeResponse {
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<ReadingProgress>,
    #[serde(default)]
    pub file_found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aligned_index: Option<i32>,
}

// ==================== Bookshelf & Groups ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookshelfWriteRequest {
    pub source_id: String,
    pub book_url: String,
    pub name: String,
    pub author: Option<String>,
    pub toc_url: String,
    pub cover_url: Option<String>,
    pub alternate_sources: Option<Vec<SearchResult>>,
    pub group_name: Option<String>,
    pub book_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookshelfSourceSwitchRequest {
    pub old_source_id: String,
    pub old_book_url: String,
    pub book: BookshelfWriteRequest,
    pub alternate_sources: Option<Vec<SearchResult>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookshelfStatusRequest {
    pub source_id: String,
    pub book_url: String,
    pub completed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookshelfInfoUpdateRequest {
    pub source_id: String,
    pub book_url: String,
    pub name: String,
    pub author: Option<String>,
    pub cover_url: Option<String>,
    pub cover_key: Option<String>,
    pub group_name: Option<String>,
    pub alternate_sources: Option<Vec<SearchResult>>,
    pub custom_variable: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverUploadResponse {
    pub cover_key: String,
    pub content_type: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct CachedBookRequest {
    pub source_id: String,
    pub book_url: String,
    pub toc_url: String,
    pub start_index: Option<i32>,
    pub end_index: Option<i32>,
    pub count: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookCacheRangeRequest {
    pub source_id: String,
    pub book_url: String,
    pub start_index: Option<i32>,
    pub end_index: Option<i32>,
    pub count: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedChaptersResponse {
    pub source_id: String,
    pub book_url: String,
    pub cached_chapter_urls: Vec<String>,
    pub cached_count: i32,
    #[serde(default)]
    pub total_chapters: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookshelfItem {
    pub source_id: String,
    pub book_url: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub toc_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter_index: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_position: Option<f64>,
    pub last_read_at: i64,
    #[serde(default)]
    pub cached_chapters: i32,
    #[serde(default)]
    pub total_chapters: i32,
    #[serde(default = "default_idle")]
    pub cache_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_error: Option<String>,
    #[serde(default)]
    pub completed: bool,
    #[serde(default)]
    pub alternate_sources: Vec<SearchResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_name: Option<String>,
    #[serde(default = "default_novel")]
    pub book_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variable: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookGroup {
    pub id: i64,
    pub name: String,
    pub sort_order: i32,
    #[serde(default)]
    pub book_count: i32,
    #[serde(default)]
    pub is_private: bool,
}

// ==================== Bookmarks & Bookmark Covers ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bookmark {
    pub id: i64,
    pub book_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book_author: Option<String>,
    pub chapter_index: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter_name: Option<String>,
    #[serde(default)]
    pub chapter_pos: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default)]
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkListResponse {
    pub items: Vec<Bookmark>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkSaveRequest {
    pub book_name: String,
    pub book_author: Option<String>,
    pub chapter_index: i32,
    pub chapter_name: Option<String>,
    #[serde(default)]
    pub chapter_pos: i32,
    pub book_text: Option<String>,
    pub content: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkUpdateRequest {
    pub book_text: Option<String>,
    pub content: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkBook {
    pub book_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book_author: Option<String>,
    pub count: i32,
    #[serde(default)]
    pub last_created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub cover_missing: bool,
    #[serde(default)]
    pub cover_attempts: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkOverviewResponse {
    pub items: Vec<BookmarkBook>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkBookKey {
    pub book_name: String,
    pub book_author: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookCoverRefreshRequest {
    #[serde(default)]
    pub books: Vec<BookmarkBookKey>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookCoverRefreshResult {
    pub fetched: i32,
    pub failed: i32,
    pub skipped: i32,
    pub marked: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookCoverAttachRequest {
    pub book_name: String,
    pub book_author: Option<String>,
    pub cover_key: Option<String>,
    pub cover_url: Option<String>,
    pub source_id: Option<String>,
    #[serde(default)]
    pub remove: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookCoverCandidate {
    pub source_id: String,
    pub book_url: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookCoverCandidateResponse {
    pub items: Vec<BookCoverCandidate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookCoverState {
    pub book_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book_author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_key: Option<String>,
    #[serde(default)]
    pub cover_missing: bool,
    #[serde(default)]
    pub cover_attempts: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkBatchDeleteRequest {
    #[serde(default)]
    pub ids: Vec<i64>,
    #[serde(default)]
    pub books: Vec<BookmarkBookKey>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkDeleteResult {
    pub deleted: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookGroupCreateRequest {
    pub name: String,
    #[serde(default)]
    pub is_private: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookGroupPrivacyRequest {
    pub name: String,
    pub is_private: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookGroupRenameRequest {
    pub old_name: String,
    pub new_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookGroupsOrderRequest {
    pub group_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookGroupUpdateRequest {
    pub source_id: String,
    pub book_url: String,
    pub group_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookKeyRequest {
    pub source_id: String,
    pub book_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookshelfBatchRequest {
    pub action: String,
    pub items: Vec<BookKeyRequest>,
    pub target_group: Option<String>,
    pub completed: Option<bool>,
}

// ==================== TTS ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsVoice {
    pub id: String,
    pub name: String,
    pub lang: String,
    pub gender: String,
    pub locale_name: String,
    #[serde(default = "default_edge")]
    pub engine: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSpeakRequest {
    pub text: String,
    #[serde(default = "default_xiaoxiao")]
    pub voice: String,
    #[serde(default)]
    pub rate: i32,
    #[serde(default)]
    pub pitch: i32,
    #[serde(default = "default_edge")]
    pub engine: String,
    pub custom_url: Option<String>,
    pub custom_header: Option<String>,
    pub custom_method: Option<String>,
    pub custom_body: Option<String>,
    pub http_tts_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSessionInfo {
    pub session_id: String,
    pub audio_url: String,
    pub events_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSessionChunkRequest {
    pub chunk_id: String,
    pub text: String,
    #[serde(default = "default_neg_one")]
    pub chapter_index: i32,
    #[serde(default = "default_neg_one")]
    pub paragraph_index: i32,
    #[serde(default = "default_edge")]
    pub engine: String,
    #[serde(default = "default_xiaoxiao")]
    pub voice: String,
    #[serde(default)]
    pub rate: i32,
    #[serde(default)]
    pub pitch: i32,
    pub custom_url: Option<String>,
    pub custom_header: Option<String>,
    pub custom_method: Option<String>,
    pub custom_body: Option<String>,
    pub http_tts_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSessionControlRequest {
    pub action: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSessionAck {
    pub accepted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSessionEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunk_id: Option<String>,
    #[serde(default = "default_neg_one")]
    pub chapter_index: i32,
    #[serde(default = "default_neg_one")]
    pub paragraph_index: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_end_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

// ==================== Replace Rules & Source Groups ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceRule {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default)]
    pub pattern: String,
    #[serde(default)]
    pub replacement: String,
    #[serde(default = "default_true")]
    pub is_regex: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_scope: Option<String>,
    #[serde(default)]
    pub scope_title: bool,
    #[serde(default = "default_true")]
    pub scope_content: bool,
    #[serde(default = "default_true")]
    pub is_enabled: bool,
    #[serde(default)]
    pub order: i32,
    #[serde(default = "default_3000")]
    pub timeout_millisecond: i64,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceRuleToggleRequest {
    pub ids: Vec<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceRuleImportRequest {
    pub rules: Option<Vec<ReplaceRule>>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceRuleImportResponse {
    pub imported: i32,
    pub updated: i32,
    pub skipped: i32,
    pub total: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceRulePreviewRequest {
    pub text: String,
    pub rule: Option<ReplaceRule>,
    pub book_name: Option<String>,
    pub source_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceRulePreviewResponse {
    pub original_text: String,
    pub cleaned_text: String,
    pub changed: bool,
    #[serde(default)]
    pub applied_rules: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchReplaceRuleRequest {
    pub action: String,
    pub ids: Vec<String>,
    pub group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchReplaceRuleResponse {
    pub ok: bool,
    pub affected: i32,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceRuleGroupSummary {
    pub name: String,
    pub rule_count: i32,
    pub enabled_count: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceRuleGroupRenameRequest {
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceRuleGroupMutationResponse {
    pub ok: bool,
    pub affected: i32,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchSourceRequest {
    pub action: String,
    pub ids: Vec<String>,
    pub group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchSourceResponse {
    pub ok: bool,
    pub affected: i32,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceGroupSummary {
    pub name: String,
    pub source_count: i32,
    pub enabled_count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcePickerResponse {
    pub items: Vec<SourceSummary>,
    pub total: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceGroupRenameRequest {
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceGroupMutationResponse {
    pub ok: bool,
    pub affected: i32,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceHealthCheckRequest {
    pub ids: Option<Vec<String>>,
    #[serde(default = "default_5000")]
    pub timeout_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceHealthCheckItem {
    pub id: String,
    pub name: String,
    pub ok: bool,
    pub latency_ms: i64,
    #[serde(default)]
    pub status_code: i32,
    pub status_category: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceHealthCheckResponse {
    pub total: i32,
    pub success_count: i32,
    pub slow_count: i32,
    pub failed_count: i32,
    pub duration_ms: i64,
    pub results: Vec<SourceHealthCheckItem>,
}

// ==================== WebDAV & Backup ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebDavEntry {
    pub name: String,
    pub path: String,
    pub directory: bool,
    pub size: i64,
    pub modified_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupImportRequest {
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebDavBookImportRequest {
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupImportSummary {
    pub sources: i32,
    pub sources_updated: i32,
    pub rules: i32,
    pub rules_updated: i32,
    pub books: i32,
    pub books_updated: i32,
    pub progress: i32,
    #[serde(default)]
    pub skipped_local: i32,
    #[serde(default)]
    pub covers_fetched: i32,
    #[serde(default)]
    pub covers_resourced: i32,
    #[serde(default)]
    pub covers_failed: i32,
    #[serde(default)]
    pub covers_queued: i32,
    #[serde(default)]
    pub bookmarks: i32,
    #[serde(default)]
    pub source_groups: i32,
}

#[derive(Debug, Clone)]
pub struct BackupShelfEntry {
    pub source_id: String,
    pub book_url: String,
    pub name: String,
    pub author: Option<String>,
    pub toc_url: String,
    pub cover_url: Option<String>,
    pub completed: bool,
    pub chapter_index: i32,
    pub read_at: i64,
    pub chapter_pos: i32,
    pub kind: crate::book_kind::ShelfKind,
    pub group_name: Option<String>,
    pub book_kind: Option<String>,
    pub variable: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BackupGroupEntry {
    pub group_id: i64,
    pub group_name: String,
    pub order: i32,
    pub built_in: bool,
    pub is_private: bool,
}

#[derive(Debug, Clone)]
pub struct BackupBookmarkEntry {
    pub book_name: String,
    pub book_author: Option<String>,
    pub chapter_index: i32,
    pub chapter_name: Option<String>,
    pub chapter_pos: i32,
    pub book_text: Option<String>,
    pub content: Option<String>,
    pub time: i64,
}

#[derive(Debug, Clone, Default)]
pub struct LibraryImportResult {
    pub imported: i32,
    pub updated: i32,
    pub progress: i32,
}

#[derive(Debug, Clone, Default)]
pub struct GroupImportResult {
    pub created: i32,
    pub assigned: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebDavInfoResponse {
    pub url: String,
    pub directory: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub file_count: i32,
    pub directory_count: i32,
    pub total_bytes: i64,
    #[serde(default)]
    pub entries: Vec<WebDavEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalBookImportItem {
    pub filename: String,
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default)]
    pub total_chapters: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalBookImportResponse {
    pub total: i32,
    pub imported: i32,
    pub failed: i32,
    #[serde(default)]
    pub results: Vec<LocalBookImportItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocaleSettingRequest {
    pub locale: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocaleSettingResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpTts {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concurrent_rate: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_check_js: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_ui: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub js_lib: Option<String>,
    #[serde(default)]
    pub enabled_cookie_jar: bool,
    #[serde(default)]
    pub last_update_time: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpTtsTestRequest {
    pub tts: HttpTts,
    #[serde(default = "default_tts_test_text")]
    pub text: String,
    #[serde(default = "default_one_f64")]
    pub speed: f64,
    #[serde(default)]
    pub voice: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpTtsImportResponse {
    pub total: i32,
    pub imported: i32,
    pub failed: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExploreCategory {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub sub_categories: Vec<ExploreCategory>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExploreSourceItem {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

// ==================== Manga Cache & Prefetch ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MangaImageItem {
    pub index: i32,
    pub key: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MangaChapterManifest {
    pub source_id: String,
    pub book_url: String,
    pub chapter_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub chapter_index: i32,
    pub total: i32,
    #[serde(default)]
    pub ready: i32,
    #[serde(default = "default_pending")]
    pub state: String,
    pub images: Vec<MangaImageItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MangaManifestRequest {
    pub source_id: String,
    pub book_url: Option<String>,
    #[serde(default)]
    pub chapter_url: String,
    #[serde(default)]
    pub chapter_index: i32,
}

#[derive(Debug, Clone)]
pub struct MangaChapterRecord {
    pub source_id: String,
    pub book_url: String,
    pub chapter_url: String,
    pub chapter_index: i32,
    pub pinned: bool,
    pub images_json: String,
    pub total: i32,
    pub ready: i32,
    pub skipped: i32,
    pub state: String,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct MangaImageRecord {
    pub url_hash: String,
    pub source_id: String,
    pub book_url: String,
    pub chapter_url: String,
    pub upstream_url: String,
    pub cache_key: String,
    pub chapter_index: i32,
    pub segment_index: i32,
    pub content_type: String,
    pub byte_size: i64,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub state: String,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub last_access_at: i64,
    pub file_path: String,
}

#[derive(Debug, Clone)]
pub struct IllustrationRecord {
    pub url_hash: String,
    pub source_id: String,
    pub book_url: String,
    pub chapter_url: String,
    pub upstream_url: String,
    pub chapter_index: i32,
    pub segment_index: i32,
    pub content_type: String,
    pub byte_size: i64,
    pub cache_key: String,
    pub state: String,
    pub created_at: i64,
    pub last_access_at: i64,
    pub file_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MangaCacheBookStat {
    pub source_id: String,
    pub book_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub image_count: i32,
    pub total_bytes: i64,
    #[serde(default)]
    pub chapter_count: i32,
    #[serde(default)]
    pub ready_chapter_count: i32,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MangaCacheStats {
    pub total_bytes: i64,
    pub quota_bytes: i64,
    pub image_count: i32,
    pub disk_bytes: i64,
    #[serde(default)]
    pub books: Vec<MangaCacheBookStat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MangaPrefetchRequest {
    pub source_id: String,
    pub book_url: Option<String>,
    pub chapter_url: Option<String>,
    #[serde(default)]
    pub from_chapter_index: i32,
    #[serde(default = "default_one_i32")]
    pub ahead: i32,
    #[serde(default)]
    pub pin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MangaPrefetchResponse {
    pub queued: bool,
    #[serde(default)]
    pub chapters: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MangaPrefetchStatus {
    pub source_id: String,
    pub book_url: String,
    #[serde(default = "default_true")]
    pub running: bool,
    #[serde(default)]
    pub done: i32,
    #[serde(default)]
    pub planned: i32,
    #[serde(default)]
    pub current_chapter_index: i32,
    #[serde(default)]
    pub done_images: i32,
    #[serde(default)]
    pub planned_images: i32,
    #[serde(default)]
    pub failed: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MangaPinResponse {
    pub source_id: String,
    pub book_url: String,
    pub pinned: bool,
}

// ==================== Audio Cache & Prefetch ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrack {
    pub index: i32,
    pub key: String,
    #[serde(default)]
    pub segment_index: i32,
    #[serde(default = "default_pending")]
    pub status: String,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub byte_size: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioChapterManifest {
    pub source_id: String,
    pub book_url: String,
    pub chapter_url: String,
    #[serde(default)]
    pub chapter_index: i32,
    pub total: i32,
    #[serde(default)]
    pub ready: i32,
    #[serde(default = "default_pending")]
    pub state: String,
    #[serde(default)]
    pub tracks: Vec<AudioTrack>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioManifestRequest {
    pub source_id: String,
    pub book_url: Option<String>,
    #[serde(default)]
    pub chapter_url: String,
    #[serde(default)]
    pub chapter_index: i32,
}

#[derive(Debug, Clone)]
pub struct AudioTrackSpec {
    pub url: String,
    pub headers_json: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AudioCacheRecord {
    pub cache_key: String,
    pub source_id: String,
    pub book_url: String,
    pub chapter_url: String,
    pub chapter_index: i32,
    pub segment_index: i32,
    pub upstream_url: String,
    pub headers_json: Option<String>,
    pub content_type: String,
    pub byte_size: i64,
    pub duration_ms: i64,
    pub state: String,
    pub last_error: Option<String>,
    pub pinned: bool,
    pub listened: bool,
    pub created_at: i64,
    pub last_access_at: i64,
    pub file_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioCacheBookStat {
    pub source_id: String,
    pub book_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub track_count: i32,
    pub total_bytes: i64,
    #[serde(default)]
    pub chapter_count: i32,
    #[serde(default)]
    pub ready_chapter_count: i32,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioCacheStats {
    pub total_bytes: i64,
    pub quota_bytes: i64,
    pub track_count: i32,
    pub disk_bytes: i64,
    #[serde(default)]
    pub books: Vec<AudioCacheBookStat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioPrefetchRequest {
    pub source_id: String,
    pub book_url: Option<String>,
    pub chapter_url: Option<String>,
    #[serde(default)]
    pub from_chapter_index: i32,
    #[serde(default = "default_one_i32")]
    pub ahead: i32,
    #[serde(default)]
    pub pin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioPrefetchResponse {
    pub queued: bool,
    #[serde(default)]
    pub chapters: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioPrefetchStatus {
    pub source_id: String,
    pub book_url: String,
    #[serde(default = "default_true")]
    pub running: bool,
    #[serde(default)]
    pub done: i32,
    #[serde(default)]
    pub planned: i32,
    #[serde(default)]
    pub current_chapter_index: i32,
    #[serde(default)]
    pub done_tracks: i32,
    #[serde(default)]
    pub planned_tracks: i32,
    #[serde(default)]
    pub failed: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioPinResponse {
    pub source_id: String,
    pub book_url: String,
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDurationRequest {
    pub key: String,
    pub duration_ms: i64,
    #[serde(default)]
    pub position_ms: i64,
}

#[derive(Debug, Clone)]
pub struct CoverCacheRow {
    pub cache_key: String,
    pub content_type: String,
    pub file_path: String,
}

#[derive(Debug, Clone)]
pub struct BookCoverRow {
    pub book_name: String,
    pub book_author: String,
    pub cover_key: Option<String>,
    pub missing_attempts: i32,
    pub last_attempt_at: i64,
    pub updated_at: i64,
}

#[cfg(test)]
mod request_refresh_tests {
    use super::BookRequest;

    #[test]
    fn book_request_refresh_defaults_false_and_accepts_alias() {
        let plain: BookRequest = serde_json::from_str(r#"{"sourceId":"s","bookUrl":"u"}"#).unwrap();
        assert!(!plain.refresh);
        let refresh: BookRequest = serde_json::from_str(r#"{"sourceId":"s","bookUrl":"u","refresh":true}"#).unwrap();
        assert!(refresh.refresh);
        let alias: BookRequest = serde_json::from_str(r#"{"sourceId":"s","bookUrl":"u","forceRefresh":true}"#).unwrap();
        assert!(alias.refresh);
    }
}
