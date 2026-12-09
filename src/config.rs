use crate::header_merger;
use serde_yaml::Value as YamlValue;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const COMIC_DIR_NAME: &str = "comic";
pub const ILLUSTRATION_DIR_NAME: &str = "images";
pub const COVER_DIR_NAME: &str = "covers";
pub const DEFAULT_IMAGE_CACHE_QUOTA_GB: f64 = 10.0;
pub const DEFAULT_IMAGE_CACHE_QUOTA_BYTES: u64 = (10.0 * 1024.0 * 1024.0 * 1024.0) as u64;
pub const DEFAULT_MAX_GLOBAL_IMAGE_FETCHES: usize = 6;
pub const DEFAULT_AUDIO_CACHE_QUOTA_GB: f64 = 20.0;
pub const DEFAULT_AUDIO_CACHE_QUOTA_BYTES: u64 = (20.0 * 1024.0 * 1024.0 * 1024.0) as u64;
pub const DEFAULT_MAX_GLOBAL_AUDIO_FETCHES: usize = 3;
pub const IMAGE_GC_INTERVAL_SECS: u64 = 5 * 60;
pub const AUDIO_GC_INTERVAL_SECS: u64 = 5 * 60;
pub const COVER_SELF_HEAL_START_DELAY_SECS: u64 = 2 * 60;
pub const COVER_SELF_HEAL_INTERVAL_SECS: u64 = 10 * 60;
pub const DEFAULT_PAGE_CACHE_QUOTA_GB: f64 = 1.0;
pub const DEFAULT_COVER_CACHE_QUOTA_GB: f64 = 0.5;
pub const DEFAULT_PAGE_CACHE_TTL_SECS: u64 = 900;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub database_path: PathBuf,
    pub cover_cache_dir: PathBuf,
    pub webdav_dir: PathBuf,
    pub local_books_dir: PathBuf,
    pub comic_cache_dir: PathBuf,
    pub illustration_cache_dir: PathBuf,
    pub audio_cache_dir: PathBuf,
    pub page_cache_dir: PathBuf,
    pub initial_admin_password: Option<String>,
    pub trusted_proxy_secret: Option<String>,
    pub secure_cookies: bool,
    pub audio_cache_quota_bytes: u64,
    pub max_global_audio_fetches: usize,
    pub audio_prefetch_enabled: bool,
    pub audio_gc_enabled: bool,
    pub image_cache_quota_bytes: u64,
    pub max_global_image_fetches: usize,
    pub manga_prefetch_enabled: bool,
    pub manga_gc_enabled: bool,
    pub cover_self_heal_enabled: bool,
    pub page_cache_quota_bytes: u64,
    pub page_cache_ttl_secs: u64,
    pub cover_cache_quota_bytes: u64,
    pub default_headers: Vec<(String, String)>,
    pub static_dir: Option<PathBuf>,
    pub webview_fetch_cmd: Option<String>,
}

pub enum LoadResult {
    Ready(ServerConfig),
    FirstRun(PathBuf),
}

impl ServerConfig {
    pub fn load() -> Result<LoadResult, String> {
        let env: BTreeMap<String, String> = std::env::vars().collect();
        let base_dir = Self::exe_directory();
        Self::load_from(&base_dir, &env)
    }

    pub fn load_from(base_dir: &Path, env: &BTreeMap<String, String>) -> Result<LoadResult, String> {
        let config_file = resolve_config_file(base_dir, env);
        let generated = if !config_file.exists() {
            let eff = Self::from_sources(&BTreeMap::new(), env)?;
            let values = eff.to_effective_values();
            if let Some(parent) = config_file.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if fs::write(&config_file, default_yaml_content(&values)).is_ok() {
                true
            } else {
                return Ok(LoadResult::Ready(eff));
            }
        } else {
            false
        };

        if generated {
            tracing::info!("[config] generated default config file: {}", config_file.display());
            if is_env_driven(env) {
                tracing::info!("[config] env-driven deployment detected, continuing startup");
                return Ok(LoadResult::Ready(Self::from_sources(&BTreeMap::new(), env)?));
            }
            return Ok(LoadResult::FirstRun(config_file));
        }

        let values = match read_yaml_values(&config_file) {
            Some(v) => v,
            None => {
                tracing::warn!(
                    "[config] failed to parse YAML at {}, falling back to env/defaults",
                    config_file.display()
                );
                return Ok(LoadResult::Ready(Self::from_sources(&BTreeMap::new(), env)?));
            }
        };
        Ok(LoadResult::Ready(Self::from_sources(&values, env)?))
    }

    pub fn from_environment() -> Result<Self, String> {
        let env: BTreeMap<String, String> = std::env::vars().collect();
        Self::from_sources(&BTreeMap::new(), &env)
    }

    pub fn from_sources(
        file_values: &BTreeMap<String, String>,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, String> {
        let pick = |env_key: &str, file_key: &str| -> Option<String> {
            env.get(env_key)
                .filter(|s| !s.trim().is_empty())
                .cloned()
                .or_else(|| {
                    file_values
                        .get(file_key)
                        .filter(|s| !s.trim().is_empty())
                        .cloned()
                })
        };
        let pick_bool = |env_key: &str, file_key: &str, default: bool| -> bool {
            match pick(env_key, file_key).as_deref() {
                Some("true") | Some("TRUE") | Some("1") => true,
                Some("false") | Some("FALSE") | Some("0") => false,
                _ => default,
            }
        };
        let pick_usize = |env_key: &str, file_key: &str, default: usize| -> usize {
            pick(env_key, file_key)
                .and_then(|s| s.trim().parse::<usize>().ok())
                .filter(|&v| v > 0)
                .unwrap_or(default)
        };
        let pick_gb = |env_key: &str, file_key: &str, default_gb: f64| -> u64 {
            let gb = pick(env_key, file_key)
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|&v| v > 0.0)
                .unwrap_or(default_gb);
            (gb * 1024.0 * 1024.0 * 1024.0) as u64
        };

        if let Some(db_type) = pick("LEGADO_DB_TYPE", "database.type") {
            let lower = db_type.trim().to_lowercase();
            if lower == "mysql" {
                return Err("已移除 MySQL 支持，请使用 sqlite".to_string());
            }
            if lower != "sqlite" && !lower.is_empty() {
                tracing::warn!(
                    "[config] database.type='{}' requested; legado-server-rs uses SQLite WAL as primary engine",
                    db_type
                );
            }
        }

        let raw_data_dir = pick("LEGADO_DATA_DIR", "data.dir").unwrap_or_else(|| {
            let root_data = Path::new("/data");
            if root_data.is_dir()
                && fs::metadata(root_data)
                    .map(|m| !m.permissions().readonly())
                    .unwrap_or(false)
            {
                "/data".to_string()
            } else {
                "./data".to_string()
            }
        });
        let data_dir = absolutize_path(Path::new(&raw_data_dir));

        let db_path = pick("LEGADO_DATABASE", "database.sqlite.file")
            .or_else(|| pick("LEGADO_DATABASE", "data.database"))
            .map(|p| absolutize_path(Path::new(&p)))
            .unwrap_or_else(|| data_dir.join("legado.sqlite"));

        let configured_headers: Vec<(String, String)> = file_values
            .iter()
            .filter_map(|(k, v)| {
                k.strip_prefix("headers.")
                    .map(|name| (name.trim().to_string(), v.clone()))
            })
            .filter(|(k, _)| !k.is_empty())
            .collect();
        let default_headers = header_merger::merge_layers(&[
            &header_merger::default_headers(),
            &configured_headers,
        ]);

        let host = pick("LEGADO_HOST", "server.host").unwrap_or_else(|| "0.0.0.0".to_string());
        let port = pick("LEGADO_PORT", "server.port")
            .and_then(|s| s.trim().parse::<u16>().ok())
            .unwrap_or(8080);

        let static_dir = pick("LEGADO_STATIC_DIR", "server.static_dir")
            .map(|p| absolutize_path(Path::new(&p)));
        let webview_fetch_cmd = pick("LEGADO_WEBVIEW_FETCH_CMD", "webview.fetch_cmd")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Ok(ServerConfig {
            host,
            port,
            database_path: db_path,
            cover_cache_dir: data_dir.join(COVER_DIR_NAME),
            webdav_dir: data_dir.join("webdav"),
            local_books_dir: data_dir.join("local_books"),
            comic_cache_dir: data_dir.join(COMIC_DIR_NAME),
            illustration_cache_dir: data_dir.join(ILLUSTRATION_DIR_NAME),
            audio_cache_dir: data_dir.join("audio"),
            page_cache_dir: data_dir.join("pages"),
            initial_admin_password: pick("ADMIN_PASSWORD", "auth.password"),
            trusted_proxy_secret: pick("LEGADO_TRUSTED_PROXY_SECRET", "auth.trusted_proxy_secret").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            secure_cookies: pick_bool("LEGADO_SECURE_COOKIES", "auth.secure_cookies", true),
            image_cache_quota_bytes: pick_gb(
                "LEGADO_MANGA_CACHE_MAX_GB",
                "cache.manga.max_gb",
                DEFAULT_IMAGE_CACHE_QUOTA_GB,
            ),
            max_global_image_fetches: pick_usize(
                "LEGADO_MAX_GLOBAL_IMAGE_FETCHES",
                "cache.manga.max_global_fetches",
                DEFAULT_MAX_GLOBAL_IMAGE_FETCHES,
            ),
            manga_prefetch_enabled: pick_bool("LEGADO_MANGA_PREFETCH", "cache.manga.prefetch", true),
            manga_gc_enabled: pick_bool("LEGADO_MANGA_GC", "cache.manga.gc", true),
            audio_cache_quota_bytes: pick_gb(
                "LEGADO_AUDIO_CACHE_MAX_GB",
                "cache.audio.max_gb",
                DEFAULT_AUDIO_CACHE_QUOTA_GB,
            ),
            max_global_audio_fetches: pick_usize(
                "LEGADO_MAX_GLOBAL_AUDIO_FETCHES",
                "cache.audio.max_global_fetches",
                DEFAULT_MAX_GLOBAL_AUDIO_FETCHES,
            ),
            audio_prefetch_enabled: pick_bool("LEGADO_AUDIO_PREFETCH", "cache.audio.prefetch", true),
            audio_gc_enabled: pick_bool("LEGADO_AUDIO_GC", "cache.audio.gc", true),
            cover_self_heal_enabled: pick_bool("LEGADO_COVER_SELFHEAL", "cover.self_heal", true),
            page_cache_quota_bytes: pick_gb("LEGADO_PAGE_CACHE_MAX_GB", "cache.page.max_gb", DEFAULT_PAGE_CACHE_QUOTA_GB),
            page_cache_ttl_secs: pick_usize("LEGADO_PAGE_CACHE_TTL_SECS", "cache.page.ttl_secs", DEFAULT_PAGE_CACHE_TTL_SECS as usize) as u64,
            cover_cache_quota_bytes: pick_gb("LEGADO_COVER_CACHE_MAX_GB", "cache.cover.max_gb", DEFAULT_COVER_CACHE_QUOTA_GB),
            default_headers,
            static_dir,
            webview_fetch_cmd,
        })
    }

    pub fn to_effective_values(&self) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        m.insert("server.host".into(), self.host.clone());
        m.insert("server.port".into(), self.port.to_string());
        m.insert(
            "database.sqlite.file".into(),
            self.database_path.display().to_string(),
        );
        m.insert("auth.secure_cookies".into(), self.secure_cookies.to_string());
        if let Some(parent) = self.database_path.parent() {
            m.insert("data.dir".into(), parent.display().to_string());
        }
        if let Some(pw) = self.initial_admin_password.as_ref().filter(|s| !s.is_empty()) {
            m.insert("auth.password".into(), pw.clone());
        }
        m.insert("cache.manga.max_gb".into(), format_gb(self.image_cache_quota_bytes));
        m.insert(
            "cache.manga.max_global_fetches".into(),
            self.max_global_image_fetches.to_string(),
        );
        m.insert(
            "cache.manga.prefetch".into(),
            self.manga_prefetch_enabled.to_string(),
        );
        m.insert("cache.manga.gc".into(), self.manga_gc_enabled.to_string());
        m.insert("cache.audio.max_gb".into(), format_gb(self.audio_cache_quota_bytes));
        m.insert(
            "cache.audio.max_global_fetches".into(),
            self.max_global_audio_fetches.to_string(),
        );
        m.insert(
            "cache.audio.prefetch".into(),
            self.audio_prefetch_enabled.to_string(),
        );
        m.insert("cache.audio.gc".into(), self.audio_gc_enabled.to_string());
        m.insert(
            "cover.self_heal".into(),
            self.cover_self_heal_enabled.to_string(),
        );
        m.insert("cache.page.max_gb".into(), format_gb(self.page_cache_quota_bytes));
        m.insert("cache.page.ttl_secs".into(), self.page_cache_ttl_secs.to_string());
        m.insert("cache.cover.max_gb".into(), format_gb(self.cover_cache_quota_bytes));
        m
    }

    pub fn exe_directory() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }
}

fn absolutize_path(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(p)
    }
}

fn format_gb(bytes: u64) -> String {
    let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if (gb - gb.round()).abs() < 1e-6 {
        format!("{}", gb.round() as u64)
    } else {
        format!("{gb:.1}")
    }
}

pub fn resolve_config_file(base_dir: &Path, env: &BTreeMap<String, String>) -> PathBuf {
    if let Some(p) = env.get("LEGADO_CONFIG_FILE").filter(|s| !s.trim().is_empty()) {
        return absolutize_path(Path::new(p));
    }
    if let Some(d) = env.get("LEGADO_DATA_DIR").filter(|s| !s.trim().is_empty()) {
        return absolutize_path(Path::new(d)).join("config").join("config.yaml");
    }
    base_dir.join("config").join("config.yaml")
}

pub fn is_env_driven(env: &BTreeMap<String, String>) -> bool {
    const KEYS: &[&str] = &[
        "ADMIN_PASSWORD",
        "LEGADO_CONFIG_FILE",
        "LEGADO_DATA_DIR",
        "LEGADO_HOST",
        "LEGADO_PORT",
        "LEGADO_DB_TYPE",
        "LEGADO_DB_URL",
        "LEGADO_DB_USER",
        "LEGADO_DB_PASSWORD",
        "LEGADO_SECURE_COOKIES",
        "LEGADO_DATABASE",
    ];
    KEYS.iter()
        .any(|k| env.get(*k).map(|v| !v.trim().is_empty()).unwrap_or(false))
}

pub fn read_yaml_values(file: &Path) -> Option<BTreeMap<String, String>> {
    if !file.exists() {
        return Some(BTreeMap::new());
    }
    let content = fs::read_to_string(file).ok()?;
    let root: YamlValue = serde_yaml::from_str(&content).ok()?;
    let mut out = BTreeMap::new();
    flatten_yaml(&root, "", &mut out);
    Some(out)
}

fn flatten_yaml(node: &YamlValue, prefix: &str, out: &mut BTreeMap<String, String>) {
    if let YamlValue::Mapping(map) = node {
        for (k, v) in map {
            let key = match k {
                YamlValue::String(s) => s.trim().to_string(),
                other => format!("{other:?}").trim().to_string(),
            };
            if key.is_empty() {
                continue;
            }
            let path = if prefix.is_empty() {
                key
            } else {
                format!("{prefix}.{key}")
            };
            match v {
                YamlValue::Mapping(_) => flatten_yaml(v, &path, out),
                YamlValue::Null => {}
                YamlValue::String(s) => {
                    let t = s.trim();
                    if !t.is_empty() {
                        out.insert(path, t.to_string());
                    }
                }
                YamlValue::Bool(b) => {
                    out.insert(path, b.to_string());
                }
                YamlValue::Number(n) => {
                    out.insert(path, n.to_string());
                }
                _ => {}
            }
        }
    }
}

pub fn default_yaml_content(values: &BTreeMap<String, String>) -> String {
    let v = |key: &str, fallback: &str| -> String {
        values
            .get(key)
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| fallback.to_string())
    };
    format!(
        r#"# =============================================================================
# Legado Server (Rust) 配置文件
#
# 优先级：环境变量 > 本文件 > 内置默认值
# 改完重启服务生效。
# =============================================================================

server:
  host: {host}
  port: {port}

data:
  dir: {data_dir}

headers:
  User-Agent: "{ua}"
  Accept-Encoding: "{ae}"

database:
  type: sqlite
  sqlite:
    file: {sqlite_file}

auth:
  password: "{password}"
  secure_cookies: {secure_cookies}

cache:
  manga:
    max_gb: {manga_gb}
    max_global_fetches: {manga_fetches}
    prefetch: {manga_prefetch}
    gc: {manga_gc}
  audio:
    max_gb: {audio_gb}
    max_global_fetches: {audio_fetches}
    prefetch: {audio_prefetch}
    gc: {audio_gc}

cover:
  self_heal: {cover_self_heal}
"#,
        host = v("server.host", "0.0.0.0"),
        port = v("server.port", "8080"),
        data_dir = v("data.dir", "./data"),
        ua = v("headers.User-Agent", "LegadoServer/0.1"),
        ae = v("headers.Accept-Encoding", "gzip, deflate"),
        sqlite_file = v("database.sqlite.file", ""),
        password = v("auth.password", ""),
        secure_cookies = v("auth.secure_cookies", "true"),
        manga_gb = v("cache.manga.max_gb", "10"),
        manga_fetches = v("cache.manga.max_global_fetches", "6"),
        manga_prefetch = v("cache.manga.prefetch", "true"),
        manga_gc = v("cache.manga.gc", "true"),
        audio_gb = v("cache.audio.max_gb", "20"),
        audio_fetches = v("cache.audio.max_global_fetches", "3"),
        audio_prefetch = v("cache.audio.prefetch", "true"),
        audio_gc = v("cache.audio.gc", "true"),
        cover_self_heal = v("cover.self_heal", "true"),
    )
}
