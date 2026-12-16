pub mod cache;
pub mod media;
pub mod rules;
pub mod shelf;
pub mod sources;

use crate::book_kind::BookKind;
use crate::models::{OrphanCachePurgeResponse, UserSession};
use base64::Engine;
use parking_lot::Mutex;
use pbkdf2::pbkdf2_hmac;
use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::Sha256;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;

pub const SESSION_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const PBKDF2_ITERATIONS: u32 = 600_000;
const SALT_BYTES: usize = 16;
const HASH_BYTES: usize = 32;
const CHAPTER_INDEX_BACKFILL_LIMIT: usize = 50;
pub const COVER_MISSING_LIMIT: i32 = 5;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("version conflict")]
    VersionConflict,
    #[error("not found: {0}")]
    NotFound(String),
    #[error("already exists: {0}")]
    AlreadyExists(String),
    #[error("invalid argument: {0}")]
    Invalid(String),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("pool error: {0}")]
    Pool(#[from] r2d2::Error),
}

pub type DbResult<T> = Result<T, DbError>;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub const SQLITE_DDL: &str = r#"
create table if not exists app_user (
  id integer primary key check (id = 1), password_hash text not null
);
create table if not exists session (
  id text primary key, csrf_token text not null, expires_at integer not null
);
create table if not exists source (
  id text primary key, name text not null, source_url text not null,
  source_group text, enabled integer not null, is_js integer not null,
  payload text not null, version integer not null, updated_at integer not null,
  has_login integer not null default 0
);
create index if not exists source_name_idx on source(name);
create index if not exists idx_source_name_nocase on source(name collate nocase);
create table if not exists reading_progress (
  source_id text not null, book_url text not null, chapter_url text not null,
  chapter_index integer not null, updated_at integer not null,
  scroll_position real not null default 0, position_ms integer,
  primary key (source_id, book_url)
);
create table if not exists cover_cache (
  cache_key text primary key, content_type text not null,
  file_path text not null default ''
);
create table if not exists app_setting (
  key text primary key, value text not null, updated_at integer not null
);
create table if not exists book_group (
  id integer primary key autoincrement,
  name text not null unique collate nocase,
  sort_order integer not null default 0,
  is_private integer not null default 0,
  created_at integer not null
);
create index if not exists idx_book_group_sort on book_group(sort_order asc, id asc);
create table if not exists bookmark (
  id integer primary key autoincrement,
  book_name text not null,
  book_author text,
  chapter_index integer not null default 0,
  chapter_name text,
  chapter_pos integer not null default 0,
  book_text text,
  content text,
  created_at integer not null,
  unique(book_name, book_author, chapter_index, chapter_pos)
);
create index if not exists idx_bookmark_book on bookmark(book_name, book_author);
create table if not exists book_cover (
  book_name text not null,
  book_author text not null default '',
  cover_key text,
  missing_attempts integer not null default 0,
  last_attempt_at integer not null default 0,
  updated_at integer not null default 0,
  primary key (book_name, book_author)
);
create table if not exists book_shelf (
  source_id text not null, book_url text not null, name text not null,
  author text, toc_url text not null, cover_url text, cover_key text,
  last_read_at integer not null, completed integer not null default 0,
  alternate_sources text, group_name text, book_kind text, variable text,
  primary key (source_id, book_url)
);
create index if not exists book_shelf_last_read_idx on book_shelf(last_read_at desc);
create index if not exists book_shelf_name_ci_idx on book_shelf(lower(name));
create index if not exists book_shelf_author_ci_idx on book_shelf(lower(coalesce(author, '')));
create table if not exists book_content_cache (
  source_id text not null, book_url text not null, chapter_url text not null,
  title text, content text not null, cached_at integer not null,
  raw_title text, raw_content text,
  primary key (source_id, book_url, chapter_url)
);
create index if not exists book_content_cache_book_idx on book_content_cache(source_id, book_url);
create table if not exists book_cache_status (
  source_id text not null, book_url text not null, total_chapters integer not null default 0,
  cached_chapters integer not null default 0, state text not null default 'idle',
  last_error text, updated_at integer not null,
  range_start integer, range_end integer,
  primary key (source_id, book_url)
);
create table if not exists source_subscription (
  id integer primary key autoincrement, url text not null unique,
  enabled integer not null, created_at integer not null, updated_at integer not null,
  last_success_at integer, last_attempt_at integer, last_error text,
  last_imported integer not null default 0, content_hash text,
  name text not null default '', type integer not null default 0,
  auto_update integer not null default 1, update_interval integer not null default 6
);
create index if not exists source_subscription_enabled_idx on source_subscription(enabled);
create table if not exists rss_source (
  id text primary key, name text not null, icon text, source_group text,
  enabled integer not null default 1, single_url integer not null default 0,
  sort_url text, custom_order integer not null default 0,
  payload text not null, updated_at integer not null
);
create table if not exists book_toc_cache (
  source_id text not null, toc_url text not null, chapters_json text not null, updated_at integer not null,
  primary key (source_id, toc_url)
);
create table if not exists book_chapter_index (
  source_id text not null, book_url text not null, chapter_url text not null,
  chapter_index integer not null, title text not null,
  primary key (source_id, book_url, chapter_url)
);
create index if not exists book_chapter_index_title_idx on book_chapter_index(lower(title));
create table if not exists source_login_state (
  source_id text primary key,
  login_info text,
  login_header text,
  source_variable text,
  source_kv text,
  cookie_jar text,
  login_expired integer not null default 0,
  login_checked_at integer,
  updated_at integer not null
);
create table if not exists replace_rule (
  id text primary key,
  name text not null,
  group_name text,
  pattern text not null,
  replacement text not null default '',
  is_regex integer not null default 1,
  scope text,
  exclude_scope text,
  scope_title integer not null default 0,
  scope_content integer not null default 1,
  is_enabled integer not null default 1,
  sort_order integer not null default 0,
  timeout_ms integer not null default 3000,
  created_at integer not null,
  updated_at integer not null
);
create index if not exists idx_replace_rule_enabled on replace_rule(is_enabled, sort_order asc);
create index if not exists idx_replace_rule_group on replace_rule(group_name);
create table if not exists http_tts (
  id integer primary key,
  name text not null,
  url text not null,
  header text,
  content_type text,
  concurrent_rate text,
  login_url text,
  login_check_js text,
  login_ui text,
  js_lib text,
  enabled_cookie_jar integer not null default 0,
  last_update_time integer not null
);
create index if not exists idx_http_tts_name on http_tts(name);
create table if not exists manga_chapter_cache (
  source_id text not null,
  book_url text not null,
  chapter_url text not null,
  chapter_index integer not null default 0,
  pinned integer not null default 0,
  images_json text not null,
  total integer not null default 0,
  ready integer not null default 0,
  skipped integer not null default 0,
  state text not null default 'pending',
  last_error text,
  created_at integer not null,
  updated_at integer not null,
  primary key (source_id, book_url, chapter_url)
);
create index if not exists idx_manga_chapter_state on manga_chapter_cache(source_id, book_url, state);
create index if not exists idx_manga_chapter_pinned on manga_chapter_cache(pinned);
create table if not exists manga_image_cache (
  url_hash text primary key,
  cache_key text not null default '',
  source_id text not null,
  book_url text not null,
  chapter_url text not null,
  chapter_index integer not null default 0,
  segment_index integer not null default 0,
  upstream_url text not null,
  content_type text not null default '',
  byte_size integer not null default 0,
  width integer,
  height integer,
  state text not null default 'pending',
  last_error text,
  created_at integer not null,
  last_access_at integer not null,
  file_path text not null default ''
);
create index if not exists idx_manga_image_key on manga_image_cache(cache_key);
create index if not exists idx_manga_image_book on manga_image_cache(source_id, book_url);
create index if not exists idx_manga_image_chapter on manga_image_cache(source_id, book_url, chapter_url, segment_index);
create index if not exists idx_manga_image_access on manga_image_cache(last_access_at asc);
create table if not exists audio_cache (
  cache_key text primary key,
  source_id text not null,
  book_url text not null,
  chapter_url text not null,
  chapter_index integer not null default 0,
  segment_index integer not null default 0,
  upstream_url text not null,
  headers_json text,
  content_type text not null default '',
  byte_size integer not null default 0,
  duration_ms integer not null default 0,
  state text not null default 'pending',
  last_error text,
  pinned integer not null default 0,
  listened integer not null default 0,
  created_at integer not null,
  last_access_at integer not null,
  file_path text not null default ''
);
create index if not exists idx_audio_cache_segment on audio_cache(source_id, book_url, chapter_url, segment_index);
create index if not exists idx_audio_cache_book on audio_cache(source_id, book_url);
create index if not exists idx_audio_cache_state on audio_cache(state);
create index if not exists idx_audio_cache_access on audio_cache(last_access_at asc);
create index if not exists idx_audio_cache_pinned on audio_cache(pinned);
create table if not exists illustration_cache (
  url_hash text primary key,
  source_id text not null,
  book_url text not null default '',
  chapter_url text not null default '',
  chapter_index integer not null default 0,
  segment_index integer not null default 0,
  upstream_url text not null,
  content_type text not null default '',
  byte_size integer not null default 0,
  cache_key text not null default '',
  state text not null default 'pending',
  created_at integer not null,
  last_access_at integer not null,
  file_path text not null default ''
);
create index if not exists idx_illustration_chapter on illustration_cache(source_id, book_url, chapter_url, segment_index);
create index if not exists idx_illustration_book on illustration_cache(source_id, book_url);
"#;

#[derive(Clone)]
pub struct Database {
    pub path: PathBuf,
    read_pool: Pool<SqliteConnectionManager>,
    write_conn: Arc<Mutex<Connection>>,
}

impl Database {
    pub fn open(path: impl AsRef<Path>) -> DbResult<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        let write_conn = Connection::open(&path)?;
        configure_sqlite(&write_conn)?;

        let manager = SqliteConnectionManager::file(&path).with_init(|c| {
            configure_sqlite(c)
        });
        let read_pool = Pool::builder().max_size(16).build(manager)?;

        Ok(Self {
            path,
            read_pool,
            write_conn: Arc::new(Mutex::new(write_conn)),
        })
    }

    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> DbResult<T>) -> DbResult<T> {
        let conn = self.read_pool.get()?;
        f(&conn)
    }

    pub fn write<T>(&self, f: impl FnOnce(&mut Connection) -> DbResult<T>) -> DbResult<T> {
        let mut conn = self.write_conn.lock();
        f(&mut conn)
    }

    pub fn initialize(&self, initial_password: Option<&str>) -> DbResult<()> {
        self.write(|db| {
            db.execute_batch(SQLITE_DDL)?;
            migrate_columns(db)?;
            heal_local_book_cache_status(db)?;
            backfill_book_kind_conn(db)?;
            let _ = cache::backfill_chapter_index_conn(db, CHAPTER_INDEX_BACKFILL_LIMIT);
            match cache::purge_orphan_text_caches_conn(db) {
                Ok(res) if res.total > 0 => {
                    tracing::info!(
                        "[db] purged orphan caches: content={} toc={} chapter_index={}",
                        res.content_rows,
                        res.toc_rows,
                        res.chapter_index_rows
                    );
                }
                _ => {}
            }

            let user_exists: bool = db
                .query_row("select 1 from app_user where id = 1", [], |_| Ok(()))
                .optional()?
                .is_some();
            if !user_exists {
                let pw = initial_password
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| DbError::Invalid("首次启动必须提供 ADMIN_PASSWORD".into()))?;
                let hash = password_hash(pw);
                db.execute(
                    "insert into app_user(id, password_hash) values(1, ?1)",
                    params![hash],
                )?;
            }
            Ok(())
        })
    }

    pub fn has_password(&self) -> DbResult<bool> {
        self.read(|db| {
            Ok(db
                .query_row("select 1 from app_user where id = 1", [], |_| Ok(()))
                .optional()?
                .is_some())
        })
    }

    pub fn verify_password(&self, password: &str) -> DbResult<bool> {
        let stored: Option<String> = self.read(|db| {
            Ok(db
                .query_row("select password_hash from app_user where id = 1", [], |r| r.get(0))
                .optional()?)
        })?;
        Ok(stored
            .as_deref()
            .map(|h| verify_password_hash(h, password))
            .unwrap_or(false))
    }

    pub fn reset_password(&self, password: &str) -> DbResult<()> {
        let hash = password_hash(password);
        self.write(|db| {
            db.execute(
                "insert into app_user(id, password_hash) values(1, ?1) on conflict(id) do update set password_hash = excluded.password_hash",
                params![hash],
            )?;
            db.execute("delete from session", [])?;
            Ok(())
        })
    }

    pub fn create_session(&self) -> DbResult<(UserSession, String)> {
        let id = random_secret_b64url();
        let csrf = random_secret_b64url();
        let expires = now_ms() + SESSION_TTL_MS;
        self.write(|db| {
            db.execute(
                "insert into session(id, csrf_token, expires_at) values(?1, ?2, ?3)",
                params![id, csrf, expires],
            )?;
            Ok((UserSession { id }, csrf))
        })
    }

    pub fn csrf_for(&self, session_id: &str) -> DbResult<Option<String>> {
        let now = now_ms();
        self.read(|db| {
            Ok(db
                .query_row(
                    "select csrf_token from session where id = ?1 and expires_at > ?2",
                    params![session_id, now],
                    |r| r.get(0),
                )
                .optional()?)
        })
    }

    pub fn has_valid_csrf_token(&self, token: &str) -> DbResult<bool> {
        let now = now_ms();
        self.read(|db| {
            Ok(db
                .query_row(
                    "select 1 from session where csrf_token = ?1 and expires_at > ?2",
                    params![token, now],
                    |_| Ok(()),
                )
                .optional()?
                .is_some())
        })
    }

    pub fn delete_session(&self, session_id: &str) -> DbResult<()> {
        self.write(|db| {
            db.execute("delete from session where id = ?1", params![session_id])?;
            Ok(())
        })
    }

    pub fn get_setting(&self, key: &str) -> DbResult<Option<String>> {
        self.read(|db| {
            Ok(db
                .query_row("select value from app_setting where key = ?1", params![key], |r| r.get(0))
                .optional()?)
        })
    }

    pub fn set_setting(&self, key: &str, value: &str) -> DbResult<()> {
        let now = now_ms();
        self.write(|db| {
            db.execute(
                "insert into app_setting(key, value, updated_at) values(?1, ?2, ?3)
                 on conflict(key) do update set value = excluded.value, updated_at = excluded.updated_at",
                params![key, value, now],
            )?;
            Ok(())
        })
    }

    pub fn backfill_book_kind_from_sources(&self) -> DbResult<()> {
        self.write(backfill_book_kind_conn)
    }

    pub fn purge_orphan_text_caches(&self) -> DbResult<OrphanCachePurgeResponse> {
        self.write(cache::purge_orphan_text_caches_conn)
    }
}

fn configure_sqlite(conn: &Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "busy_timeout", 10_000i64)?;
    conn.pragma_update(None, "foreign_keys", true)?;
    Ok(())
}

fn table_columns(db: &Connection, table: &str) -> DbResult<HashSet<String>> {
    let mut stmt = db.prepare(&format!("pragma table_info({table})"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    let mut set = HashSet::new();
    for r in rows {
        set.insert(r?.to_ascii_lowercase());
    }
    Ok(set)
}

fn ensure_col(db: &Connection, table: &str, cols: &HashSet<String>, col: &str, ddl: &str) -> DbResult<()> {
    if !cols.is_empty() && !cols.contains(&col.to_ascii_lowercase()) {
        db.execute(&format!("alter table {table} add column {col} {ddl}"), [])?;
    }
    Ok(())
}

fn migrate_columns(db: &Connection) -> DbResult<()> {
    let bg = table_columns(db, "book_group")?;
    ensure_col(db, "book_group", &bg, "is_private", "integer not null default 0")?;

    let rp = table_columns(db, "reading_progress")?;
    ensure_col(db, "reading_progress", &rp, "scroll_position", "real not null default 0")?;
    ensure_col(db, "reading_progress", &rp, "position_ms", "integer")?;

    let bs = table_columns(db, "book_shelf")?;
    ensure_col(db, "book_shelf", &bs, "completed", "integer not null default 0")?;
    ensure_col(db, "book_shelf", &bs, "alternate_sources", "text")?;
    ensure_col(db, "book_shelf", &bs, "group_name", "text")?;
    ensure_col(db, "book_shelf", &bs, "book_kind", "text")?;
    ensure_col(db, "book_shelf", &bs, "variable", "text")?;

    let src = table_columns(db, "source")?;
    if !src.is_empty() && !src.contains("has_login") {
        db.execute("alter table source add column has_login integer not null default 0", [])?;
        db.execute(
            "update source set has_login = 1 where payload like '%\"loginUi\"%' or payload like '%\"loginUrl\"%' or payload like '%\"loginCheckJs\"%'",
            [],
        )?;
    }

    let sub = table_columns(db, "source_subscription")?;
    ensure_col(db, "source_subscription", &sub, "name", "text not null default ''")?;
    ensure_col(db, "source_subscription", &sub, "type", "integer not null default 0")?;
    ensure_col(db, "source_subscription", &sub, "auto_update", "integer not null default 1")?;
    ensure_col(db, "source_subscription", &sub, "update_interval", "integer not null default 6")?;

    let bcc = table_columns(db, "book_content_cache")?;
    ensure_col(db, "book_content_cache", &bcc, "raw_title", "text")?;
    ensure_col(db, "book_content_cache", &bcc, "raw_content", "text")?;

    let bcs = table_columns(db, "book_cache_status")?;
    ensure_col(db, "book_cache_status", &bcs, "range_start", "integer")?;
    ensure_col(db, "book_cache_status", &bcs, "range_end", "integer")?;

    let mic = table_columns(db, "manga_image_cache")?;
    ensure_col(db, "manga_image_cache", &mic, "chapter_index", "integer not null default 0")?;
    ensure_col(db, "manga_image_cache", &mic, "segment_index", "integer not null default 0")?;
    ensure_col(db, "manga_image_cache", &mic, "state", "text not null default 'pending'")?;
    ensure_col(db, "manga_image_cache", &mic, "last_error", "text")?;
    ensure_col(db, "manga_image_cache", &mic, "file_path", "text not null default ''")?;

    let sls = table_columns(db, "source_login_state")?;
    ensure_col(db, "source_login_state", &sls, "login_expired", "integer not null default 0")?;
    ensure_col(db, "source_login_state", &sls, "login_checked_at", "integer")?;

    for tbl in ["audio_cache", "cover_cache"] {
        let c = table_columns(db, tbl)?;
        ensure_col(db, tbl, &c, "file_path", "text not null default ''")?;
    }

    Ok(())
}

fn heal_local_book_cache_status(db: &Connection) -> DbResult<()> {
    db.execute(
        "update book_cache_status set state = 'ready', last_error = null
         where (source_id = 'loc_book' or book_url like 'local://%') and state = 'failed'",
        [],
    )?;
    Ok(())
}

fn backfill_book_kind_conn(db: &mut Connection) -> DbResult<()> {
    let mut payloads: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = db.prepare("select id, payload from source")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for r in rows {
            let (id, p) = r?;
            payloads.insert(id, p);
        }
    }
    let mut updates: Vec<(String, String, String)> = Vec::new();
    {
        let mut stmt = db.prepare(
            "select source_id, book_url, book_kind from book_shelf where book_kind is null or trim(book_kind) = '' or lower(book_kind) = 'novel'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?;
        for r in rows {
            let (sid, url, cur) = r?;
            if BookKind::is_local_ref(Some(&sid), Some(&url)) {
                if cur.as_deref() != Some("local") {
                    updates.push((sid, url, "local".to_string()));
                }
                continue;
            }
            let payload = payloads.get(&sid).map(String::as_str);
            if let Some(resolved) = BookKind::resolve_or_none(None, Some(&url), payload) {
                if cur.as_deref() != Some(resolved.as_str()) {
                    updates.push((sid, url, resolved));
                }
            }
        }
    }
    if !updates.is_empty() {
        let tx = db.transaction()?;
        {
            let mut stmt = tx.prepare(
                "update book_shelf set book_kind = ?1 where source_id = ?2 and book_url = ?3",
            )?;
            for (sid, url, kind) in updates {
                stmt.execute(params![kind, sid, url])?;
            }
        }
        tx.commit()?;
    }
    Ok(())
}

pub fn random_secret_b64url() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn password_hash(password: &str) -> String {
    let mut salt = [0u8; SALT_BYTES];
    rand::thread_rng().fill_bytes(&mut salt);
    let mut digest = [0u8; HASH_BYTES];
    pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt, PBKDF2_ITERATIONS, &mut digest);
    format!(
        "pbkdf2-sha256${}${}${}",
        PBKDF2_ITERATIONS,
        base64::engine::general_purpose::STANDARD.encode(salt),
        base64::engine::general_purpose::STANDARD.encode(digest)
    )
}

pub fn verify_password_hash(stored: &str, password: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 4 || parts[0] != "pbkdf2-sha256" {
        return false;
    }
    let Ok(iterations) = parts[1].parse::<u32>() else {
        return false;
    };
    let Ok(salt) = base64::engine::general_purpose::STANDARD.decode(parts[2]) else {
        return false;
    };
    let Ok(expected) = base64::engine::general_purpose::STANDARD.decode(parts[3]) else {
        return false;
    };
    let mut actual = vec![0u8; expected.len()];
    pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt, iterations, &mut actual);
    actual.ct_eq(&expected).into()
}

pub fn build_search_snippet(content: &str, query: &str) -> String {
    if content.is_empty() {
        return String::new();
    }
    let flat: String = content
        .split(|c: char| c.is_whitespace() || c == '\u{00a0}' || c == '\u{3000}')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if flat.is_empty() {
        return String::new();
    }
    let needle: String = query
        .split(|c: char| c.is_whitespace() || c == '\u{00a0}' || c == '\u{3000}')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let chars: Vec<char> = flat.chars().collect();
    let max_len = 120usize;
    if needle.is_empty() {
        return chars.iter().take(max_len).collect();
    }
    let flat_lower = flat.to_lowercase();
    let needle_lower = needle.to_lowercase();
    let Some(byte_hit) = flat_lower.find(&needle_lower) else {
        return chars.iter().take(max_len).collect();
    };
    let char_hit = flat_lower[..byte_hit].chars().count().min(chars.len());
    let needle_chars = needle.chars().count();
    let start = char_hit.saturating_sub(40);
    let end = (char_hit + needle_chars + 40).min(chars.len());
    let body: String = chars[start..end].iter().collect::<String>().trim().to_string();
    if body.is_empty() {
        return chars.iter().take(max_len).collect();
    }
    let prefix = if start > 0 { "…" } else { "" };
    let suffix = if end < chars.len() { "…" } else { "" };
    let combined = format!("{prefix}{body}{suffix}");
    combined.chars().take(max_len).collect()
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::sources::parse_cookie_entries;
    use crate::models::{
        BookmarkSaveRequest, BookshelfWriteRequest, Chapter, ChapterContent, ReadingProgress,
        ReplaceRule,
    };

    #[test]
    fn initializes_all_23_tables_and_auth_and_shelf_lifecycle() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(tmp.path().join("legado.sqlite")).unwrap();
        db.initialize(Some("secret123")).unwrap();

        assert!(db.has_password().unwrap());
        assert!(db.verify_password("secret123").unwrap());
        assert!(!db.verify_password("wrong").unwrap());

        let (sess, csrf) = db.create_session().unwrap();
        assert_eq!(db.csrf_for(&sess.id).unwrap().as_deref(), Some(csrf.as_str()));
        assert!(db.has_valid_csrf_token(&csrf).unwrap());

        // Source import preserves manual group on subsequent import when apply_groups=false
        let raw = r#"{"bookSourceUrl":"https://demo.test","bookSourceName":"Demo","bookSourceGroup":"Orig","enabled":true,"loginUrl":"https://demo.test/login"}"#;
        let r1 = db.import_sources(&[raw.to_string()], true, true).unwrap();
        assert_eq!(r1.imported, 1);
        assert_eq!(db.list_source_groups().unwrap().len(), 1);

        db.batch_update_sources(&["https://demo.test".into()], "set_group", Some("Custom")).unwrap();
        let r2 = db.import_sources(&[raw.to_string()], true, false).unwrap();
        assert_eq!(r2.updated, 1);
        let listed = db.list_sources(None).unwrap();
        assert_eq!(listed[0].group.as_deref(), Some("Custom"));

        // Login-status summary: presence-only metadata, then full clear resets it.
        assert!(listed[0].has_login);
        assert!(!listed[0].logged_in);
        assert_eq!(listed[0].cookie_count, 0);
        assert_eq!(listed[0].login_updated_at, None);
        db.set_source_cookie("https://demo.test", "https://demo.test/login", "session=abc; uid=42").unwrap();
        db.save_source_login_info("https://demo.test", HashMap::from([("u".to_string(), "alice".to_string())])).unwrap();
        let listed = db.list_sources(None).unwrap();
        assert!(listed[0].logged_in);
        assert_eq!(listed[0].cookie_count, 2);
        assert!(listed[0].login_updated_at.unwrap() > 0);
        assert_eq!(listed[0].login_expired, None);
        let (stored_logged_in, _, stored_cookies) = db.get_source_login_status("https://demo.test");
        assert!(stored_logged_in);
        assert_eq!(stored_cookies, 2);
        // Persisted live-check expiry surfaces in list/detail and clears on new credentials.
        db.set_source_login_expired("https://demo.test", true).unwrap();
        let listed = db.list_sources(None).unwrap();
        assert_eq!(listed[0].login_expired, Some(true));
        assert!(db.get_source_login_state("https://demo.test").unwrap().login_expired);
        db.set_source_cookie("https://demo.test", "https://demo.test/login", "session=xyz").unwrap();
        // Automatic Set-Cookie harvest must not clear a live-check expiry.
        assert_eq!(db.list_sources(None).unwrap()[0].login_expired, Some(true));
        db.clear_source_login_expired("https://demo.test").unwrap();
        let listed = db.list_sources(None).unwrap();
        assert_eq!(listed[0].login_expired, None);
        assert!(!db.get_source_login_state("https://demo.test").unwrap().login_expired);
        db.clear_source_login_state("https://demo.test").unwrap();
        let listed = db.list_sources(None).unwrap();
        assert!(!listed[0].logged_in);
        assert_eq!(listed[0].cookie_count, 0);
        assert_eq!(listed[0].login_updated_at, None);

        // Bookshelf, TOC, content, progress, bookmark handoff
        let item = db
            .save_bookshelf(
                &BookshelfWriteRequest {
                    source_id: "https://demo.test".into(),
                    book_url: "https://demo.test/b/1".into(),
                    name: "《测试小说》".into(),
                    author: Some("作者甲".into()),
                    toc_url: "https://demo.test/b/1/toc".into(),
                    cover_url: Some("https://demo.test/cover.jpg".into()),
                    alternate_sources: None,
                    group_name: None,
                    book_kind: None,
                },
                Some(("ck1", "image/jpeg", Some("测试小说 (0123456789abcdef0123).jpg"))),
            )
            .unwrap();
        assert_eq!(item.name, "测试小说");
        assert_eq!(item.cover_key.as_deref(), Some("ck1"));

        db.save_toc_cache(
            "https://demo.test",
            "https://demo.test/b/1/toc",
            &[Chapter { index: 0, title: "第一章 初遇".into(), url: "https://demo.test/c/1".into() }],
        )
        .unwrap();
        db.cache_book_content(
            "https://demo.test",
            "https://demo.test/b/1",
            "https://demo.test/c/1",
            &ChapterContent {
                title: Some("第一章 初遇".into()),
                content: "这是正文里的秘密关键词内容".into(),
                raw_title: None,
                raw_content: None,
            },
        )
        .unwrap();

        let hits = db.search_content("秘密关键词", 20, None, None).unwrap();
        assert_eq!(hits.total, 1);
        assert!(hits.items[0].snippet.as_deref().unwrap().contains("秘密关键词"));

        db.save_progress(&ReadingProgress {
            source_id: "https://demo.test".into(),
            book_url: "https://demo.test/b/1".into(),
            chapter_url: "https://demo.test/c/1".into(),
            chapter_index: 0,
            scroll_position: 0.42,
            updated_at: 0,
            chapter_title: None,
            position_ms: None,
            book_kind: None,
        })
        .unwrap();

        // Bookmark preserves cover_key handoff into book_cover when removing from shelf
        let bm = db
            .save_bookmark(&BookmarkSaveRequest {
                book_name: "测试小说".into(),
                book_author: Some("作者甲".into()),
                chapter_index: 0,
                chapter_name: Some("第一章 初遇".into()),
                chapter_pos: 10,
                book_text: Some("摘录".into()),
                content: Some("笔记".into()),
            })
            .unwrap();
        assert_eq!(bm.book_name, "测试小说");

        let orphan = db.remove_bookshelf("https://demo.test", "https://demo.test/b/1").unwrap();
        assert!(orphan.is_none());
        let bc = db.get_book_cover("测试小说", Some("作者甲")).unwrap().unwrap();
        assert_eq!(bc.cover_key.as_deref(), Some("ck1"));

        // Replace rule CRUD
        let rule = db
            .save_replace_rule(&ReplaceRule {
                id: String::new(),
                name: "去广告".into(),
                group: Some("默认".into()),
                pattern: "广告".into(),
                replacement: "".into(),
                is_regex: false,
                scope: None,
                exclude_scope: None,
                scope_title: false,
                scope_content: true,
                is_enabled: true,
                order: 1,
                timeout_millisecond: 3000,
                created_at: 0,
                updated_at: 0,
            })
            .unwrap();
        assert!(!rule.id.is_empty());
        assert_eq!(db.get_enabled_replace_rules().unwrap().len(), 1);
    }

    #[test]
    fn cookies_shared_across_source_subdomains_and_preserve_domains() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(tmp.path().join("legado.sqlite")).unwrap();
        db.initialize(Some("secret123")).unwrap();
        let src = "https://www.qidian.com";

        // Plain cookie string imported on www must also reach my./m. subdomains.
        db.set_source_cookie(src, src, "ywguid=abc; w_tsfp=def").unwrap();
        let my_cookie = db.get_source_cookie(src, "https://my.qidian.com/");
        assert!(my_cookie.contains("ywguid=abc"));
        assert!(my_cookie.contains("w_tsfp=def"));

        // Cookie-Editor JSON keeps each item's domain and keeps third-party cookies isolated.
        let json = r#"[
            {"name":"token","value":"t1","domain":".qidian.com"},
            {"name":"sid","value":"s1","domain":"www.qidian.com"},
            {"name":"hm","value":"h1","domain":"hm.baidu.com"}
        ]"#;
        let entries = parse_cookie_entries(json);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].domain.as_deref(), Some(".qidian.com"));
        db.set_source_cookie(src, src, json).unwrap();

        let chapter_cookie = db.get_source_cookie(src, "https://m.qidian.com/chapter/1");
        assert!(chapter_cookie.contains("token=t1"));
        assert!(chapter_cookie.contains("sid=s1"));
        assert!(!chapter_cookie.contains("hm=h1"));
        let baidu_cookie = db.get_source_cookie(src, "https://hm.baidu.com/hm.js");
        assert!(baidu_cookie.contains("hm=h1"));
        assert!(!baidu_cookie.contains("token=t1"));

        let uk_src = "https://www.foo.co.uk";
        db.set_source_cookie(uk_src, uk_src, "uk=1").unwrap();
        assert!(db.get_source_cookie(uk_src, "https://api.foo.co.uk/").contains("uk=1"));
        assert!(!db.get_source_cookie(uk_src, "https://bar.co.uk/").contains("uk=1"));
    }
}
