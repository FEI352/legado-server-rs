use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

pub const DEFAULT_LOCALE: &str = "zh-CN";
pub const SUPPORTED_LOCALES: &[&str] = &["zh-CN", "zh-TW", "en-US", "ja-JP"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    pub code: String,
    pub message: String,
}

pub fn match_locale(header: Option<&str>) -> &'static str {
    let Some(h) = header.filter(|s| !s.trim().is_empty()) else {
        return DEFAULT_LOCALE;
    };
    for token in h.split(',') {
        let tag = token.split(';').next().unwrap_or("").trim().to_lowercase();
        if tag.starts_with("zh-tw")
            || tag.starts_with("zh-hk")
            || tag.starts_with("zh-hant")
            || tag.starts_with("zh-mo")
        {
            return "zh-TW";
        }
        if tag.starts_with("zh") {
            return "zh-CN";
        }
        if tag.starts_with("ja") {
            return "ja-JP";
        }
        if tag.starts_with("en") {
            return "en-US";
        }
    }
    DEFAULT_LOCALE
}

pub fn normalize_locale(locale: Option<&str>) -> Option<&'static str> {
    let lower = locale?.trim().to_lowercase();
    match lower.as_str() {
        "zh-cn" | "zh" | "zh-hans" => Some("zh-CN"),
        "zh-tw" | "zh-hk" | "zh-hant" | "zh-mo" => Some("zh-TW"),
        "en-us" | "en" | "en-gb" => Some("en-US"),
        "ja-jp" | "ja" => Some("ja-JP"),
        _ => None,
    }
}

fn lookup_message(locale: &str, code: &str) -> Option<&'static str> {
    match locale {
        "zh-TW" => match code {
            "unauthenticated" => Some("請先登入"),
            "csrf_invalid" => Some("請求驗證失敗"),
            "invalid_credentials" => Some("密碼錯誤"),
            "rate_limited" => Some("嘗試過於頻繁，請稍後再試"),
            "invalid_text" => Some("朗讀文字不能為空"),
            "tts_session_not_found" => Some("朗讀會話不存在"),
            "tts_failed" => Some("語音合成失敗"),
            "invalid_tts_action" => Some("不支援的朗讀操作"),
            "source_execution_failed" => Some("書源執行失敗"),
            "invalid_backup" => Some("備份檔案無效"),
            "invalid_path" => Some("路徑無效"),
            "not_found" => Some("找不到請求的資源"),
            "invalid_group" => Some("分組名稱不能為空"),
            "group_not_found" => Some("分組不存在"),
            "invalid_browser_result" => Some("設定結果格式無效"),
            "browser_session_expired" => Some("內建瀏覽器工作階段已失效，請重新開啟設定中心"),
            "invalid_settings_result" => Some("設定結果無法識別"),
            "import_url_required" => Some("請填寫書源網址"),
            "import_url_scheme" => Some("僅支援 HTTP(S) 網址"),
            "import_target_blocked" => Some("拒絕存取內網或本機位址"),
            "import_payload_too_large" => Some("書源檔案超出大小上限"),
            "import_content_invalid" => Some("該網址回傳的內容不是有效的書源 JSON"),
            "import_empty" => Some("未從該網址解析出任何書源"),
            "import_ticket_expired" => Some("預覽已過期，請重新拉取"),
            "import_selection_empty" => Some("沒有選中任何可匯入的書源"),
            "invalid_locale" => Some("不支援的語言代碼"),
            "unsupported_format" => Some("不支援的檔案格式"),
            "file_too_large" => Some("檔案超出大小限制"),
            "empty_selection" => Some("請先選擇需要操作的書源"),
            "invalid_action" => Some("無效的批量操作"),
            "batch_failed" => Some("批量操作失敗"),
            "invalid_keyword" => Some("請輸入搜尋關鍵字"),
            "invalid_subscription" => Some("訂閱網址或識別碼無效"),
            "invalid_id" => Some("缺少有效的 ID 識別碼"),
            "invalid_rule" => Some("規則匹配模式不能為空"),
            "invalid_content" => Some("缺少書源或章節網址"),
            "invalid_bookshelf" => Some("書架資料或書籍識別碼無效"),
            "invalid_book" => Some("缺少檔案路徑"),
            "invalid_progress" => Some("閱讀進度資料無效"),
            "invalid_request" => Some("無效的請求參數"),
            "missing_parameter" => Some("缺少必要參數"),
            "tts_session_busy" => Some("朗讀隊列已滿"),
            "group_exists" => Some("分組已存在或建立失敗"),
            "group_error" => Some("重新命名分組失敗"),
            "read_failed" => Some("讀取檔案失敗"),
            "too_large" => Some("檔案超過大小限制"),
            _ => None,
        },
        "en-US" => match code {
            "unauthenticated" => Some("Authentication required"),
            "csrf_invalid" => Some("CSRF token validation failed"),
            "invalid_credentials" => Some("Invalid password"),
            "rate_limited" => Some("Too many attempts, please try again later"),
            "invalid_text" => Some("Speech text cannot be empty"),
            "tts_session_not_found" => Some("TTS session not found"),
            "tts_failed" => Some("Speech synthesis failed"),
            "invalid_tts_action" => Some("Unsupported TTS action"),
            "source_execution_failed" => Some("Book source execution failed"),
            "invalid_backup" => Some("Invalid backup package"),
            "invalid_path" => Some("Invalid path"),
            "not_found" => Some("Requested resource not found"),
            "invalid_group" => Some("Group name cannot be empty"),
            "group_not_found" => Some("Group not found"),
            "invalid_browser_result" => Some("Invalid settings result format"),
            "browser_session_expired" => Some("Built-in browser session expired, please reopen the settings center"),
            "invalid_settings_result" => Some("Unrecognizable settings result"),
            "import_url_required" => Some("Please enter a book source URL"),
            "import_url_scheme" => Some("Only HTTP(S) URLs are supported"),
            "import_target_blocked" => Some("Access to local or private network addresses is blocked"),
            "import_payload_too_large" => Some("The book source file exceeds the size limit"),
            "import_content_invalid" => Some("The URL did not return valid book source JSON"),
            "import_empty" => Some("No book sources were parsed from this URL"),
            "import_ticket_expired" => Some("The preview expired, please fetch again"),
            "import_selection_empty" => Some("No importable book sources were selected"),
            "invalid_locale" => Some("Unsupported language code"),
            "unsupported_format" => Some("Unsupported file format"),
            "file_too_large" => Some("File exceeds size limit"),
            "empty_selection" => Some("Please select sources to operate on"),
            "invalid_action" => Some("Invalid batch operation"),
            "batch_failed" => Some("Batch operation failed"),
            "invalid_keyword" => Some("Please enter a search keyword"),
            "invalid_subscription" => Some("Invalid subscription URL or ID"),
            "invalid_id" => Some("Missing valid ID"),
            "invalid_rule" => Some("Rule pattern cannot be empty"),
            "invalid_content" => Some("Missing book source or chapter URL"),
            "invalid_bookshelf" => Some("Invalid bookshelf data or book identifier"),
            "invalid_book" => Some("Missing file path"),
            "invalid_progress" => Some("Invalid reading progress data"),
            "invalid_request" => Some("Invalid request parameter"),
            "missing_parameter" => Some("Missing required parameter"),
            "tts_session_busy" => Some("TTS playback queue is full"),
            "group_exists" => Some("Group already exists or creation failed"),
            "group_error" => Some("Failed to rename group"),
            "read_failed" => Some("Failed to read file"),
            "too_large" => Some("File exceeds size limit"),
            _ => None,
        },
        "ja-JP" => match code {
            "unauthenticated" => Some("ログインが必要です"),
            "csrf_invalid" => Some("リクエストの検証に失敗しました"),
            "invalid_credentials" => Some("パスワードが正しくありません"),
            "rate_limited" => Some("試行回数が多すぎます。しばらくしてから再試行してください"),
            "invalid_text" => Some("読み上げテキストを入力してください"),
            "tts_session_not_found" => Some("読み上げセッションが見つかりません"),
            "tts_failed" => Some("音声合成に失敗しました"),
            "invalid_tts_action" => Some("サポートされていない音声操作です"),
            "source_execution_failed" => Some("ブックソースの実行に失敗しました"),
            "invalid_backup" => Some("バックアップファイルが無効です"),
            "invalid_path" => Some("パスが無効です"),
            "not_found" => Some("リソースが見つかりません"),
            "invalid_group" => Some("グループ名を入力してください"),
            "group_not_found" => Some("グループが見つかりません"),
            "invalid_browser_result" => Some("設定結果の形式が無効です"),
            "browser_session_expired" => Some("内蔵ブラウザのセッションが無効です。設定センターを開き直してください"),
            "invalid_settings_result" => Some("設定結果を認識できません"),
            "import_url_required" => Some("書源のURLを入力してください"),
            "import_url_scheme" => Some("HTTP(S) のURLのみ対応しています"),
            "import_target_blocked" => Some("ローカルまたはプライベートネットワークへのアクセスは拒否されました"),
            "import_payload_too_large" => Some("書源ファイルがサイズ上限を超えています"),
            "import_content_invalid" => Some("このURLが返した内容は有効な書源JSONではありません"),
            "import_empty" => Some("このURLから書源を解析できませんでした"),
            "import_ticket_expired" => Some("プレビューの有効期限が切れました。再取得してください"),
            "import_selection_empty" => Some("インポート可能な書源が選択されていません"),
            "invalid_locale" => Some("サポートされていない言語コードです"),
            "unsupported_format" => Some("サポートされていないファイル形式です"),
            "file_too_large" => Some("ファイルサイズが上限を超えています"),
            "empty_selection" => Some("操作するブックソースを選択してください"),
            "invalid_action" => Some("無効な一括操作です"),
            "batch_failed" => Some("一括操作に失敗しました"),
            "invalid_keyword" => Some("検索キーワードを入力してください"),
            "invalid_subscription" => Some("購読URLまたはIDが無効です"),
            "invalid_id" => Some("有効なIDが指定されていません"),
            "invalid_rule" => Some("置換ルールパターンを入力してください"),
            "invalid_content" => Some("ブックソースまたは章URLが不足しています"),
            "invalid_bookshelf" => Some("本棚データまたは書籍識別子が無効です"),
            "invalid_book" => Some("ファイルパスが指定されていません"),
            "invalid_progress" => Some("読書進捗データが無効です"),
            "invalid_request" => Some("無効なリクエストパラメータです"),
            "missing_parameter" => Some("必要なパラメータが不足しています"),
            "tts_session_busy" => Some("読み上げキューが満杯です"),
            "group_exists" => Some("グループが既に存在するか作成に失敗しました"),
            "group_error" => Some("グループ名の変更に失敗しました"),
            "read_failed" => Some("ファイルの読み込みに失敗しました"),
            "too_large" => Some("ファイルサイズが制限を超えています"),
            _ => None,
        },
        _ => match code {
            "unauthenticated" => Some("请先登录"),
            "csrf_invalid" => Some("请求验证失败"),
            "invalid_credentials" => Some("密码错误"),
            "rate_limited" => Some("尝试过于频繁，请稍后再试"),
            "invalid_text" => Some("朗读文本不能为空"),
            "tts_session_not_found" => Some("朗读会话不存在"),
            "tts_failed" => Some("语音合成失败"),
            "invalid_tts_action" => Some("不支持的朗读操作"),
            "source_execution_failed" => Some("书源执行失败"),
            "invalid_backup" => Some("备份文件无效"),
            "invalid_path" => Some("路径无效"),
            "not_found" => Some("未找到请求的资源"),
            "invalid_group" => Some("分组名称不能为空"),
            "group_not_found" => Some("分组不存在"),
            "invalid_browser_result" => Some("设置结果格式无效"),
            "browser_session_expired" => Some("内置浏览器会话已失效，请重新打开设置中心"),
            "invalid_settings_result" => Some("设置结果无法识别"),
            "import_url_required" => Some("请填写书源地址"),
            "import_url_scheme" => Some("仅支持 HTTP(S) 地址"),
            "import_target_blocked" => Some("拒绝访问内网或本机地址"),
            "import_payload_too_large" => Some("书源文件超出大小上限"),
            "import_content_invalid" => Some("该地址返回的内容不是有效的书源 JSON"),
            "import_empty" => Some("未从该地址解析出任何书源"),
            "import_ticket_expired" => Some("预览已过期，请重新拉取"),
            "import_selection_empty" => Some("没有选中任何可导入的书源"),
            "invalid_locale" => Some("不支持的语言代码"),
            "unsupported_format" => Some("不支持的文件格式"),
            "file_too_large" => Some("文件超出大小限制"),
            "empty_selection" => Some("请先选择需要操作的书源"),
            "invalid_action" => Some("无效的批量操作"),
            "batch_failed" => Some("批量操作失败"),
            "invalid_keyword" => Some("请输入搜索关键词"),
            "invalid_subscription" => Some("订阅地址或标识无效"),
            "invalid_id" => Some("缺少有效的 ID 标识"),
            "invalid_rule" => Some("规则匹配模式不能为空"),
            "invalid_content" => Some("缺少书源或章节地址"),
            "invalid_bookshelf" => Some("书架数据或书籍标识无效"),
            "invalid_book" => Some("缺少文件路径"),
            "invalid_progress" => Some("阅读进度数据无效"),
            "invalid_request" => Some("无效的请求参数"),
            "missing_parameter" => Some("缺少必要参数"),
            "tts_session_busy" => Some("朗读队列已满"),
            "group_exists" => Some("分组已存在或创建失败"),
            "group_error" => Some("重命名分组失败"),
            "read_failed" => Some("读取文件失败"),
            "too_large" => Some("文件超过大小限制"),
            _ => None,
        },
    }
}

pub fn resolve_message(code: &str, fallback: &str, accept_language: Option<&str>) -> String {
    let locale = match_locale(accept_language);
    if let Some(msg) = lookup_message(locale, code) {
        return msg.to_string();
    }
    if !fallback.trim().is_empty() {
        return fallback.to_string();
    }
    code.to_string()
}

pub fn api_error_response(
    status: StatusCode,
    code: &str,
    fallback: &str,
    headers: &HeaderMap,
) -> Response {
    let accept = headers
        .get(axum::http::header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok());
    let message = resolve_message(code, fallback, accept);
    (
        status,
        Json(ApiError {
            code: code.to_string(),
            message,
        }),
    )
        .into_response()
}

pub fn api_error_raw(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(ApiError {
            code: code.to_string(),
            message: message.into(),
        }),
    )
        .into_response()
}
