use super::cache::replace_chapter_index;
use super::{now_ms, Database, DbError, DbResult, COVER_MISSING_LIMIT};
use crate::book_kind::{BookKind, LOC_BOOK_SOURCE_ID};
use crate::models::{
    BackupBookmarkEntry, BackupGroupEntry, BackupShelfEntry, BookGroup, Bookmark, BookmarkBook,
    BookmarkBookKey, BookmarkSaveRequest, BookmarkUpdateRequest, BookshelfBatchRequest,
    BookshelfInfoUpdateRequest, BookshelfItem, BookshelfWriteRequest, Chapter, GroupImportResult,
    LibraryImportResult, ReadingProgress, SearchResult, CUSTOM_VARIABLE_KEY,
};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};

pub fn sanitize_book_name(raw: &str) -> String {
    let first = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(raw.trim());
    let collapsed = first.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .trim_matches(|c| matches!(c, '《' | '》' | '"' | '\'' | '「' | '」' | ' '))
        .to_string()
}

pub fn is_self_cover_reference(url: &str) -> bool {
    let u = url.trim();
    u.starts_with("/api/covers/") || u.contains("/api/covers/")
}

#[derive(Debug, Clone)]
pub struct ParsedLocalBook {
    pub title: String,
    pub author: Option<String>,
    pub intro: Option<String>,
    pub cover_bytes: Option<Vec<u8>>,
    pub cover_content_type: Option<String>,
    pub chapters: Vec<(String, String)>,
}

const SHELF_SELECT: &str = "
select s.source_id, s.book_url, s.name, s.author, s.toc_url, s.cover_key, s.cover_url,
       p.chapter_index, p.scroll_position, s.last_read_at,
       coalesce(c.cached_chapters, 0), coalesce(c.total_chapters, 0),
       coalesce(c.state, 'idle'), c.last_error, s.completed, s.alternate_sources,
       s.group_name, s.book_kind, p.position_ms, s.variable
from book_shelf s
left join reading_progress p on p.source_id = s.source_id and p.book_url = s.book_url
left join book_cache_status c on c.source_id = s.source_id and c.book_url = s.book_url
";

fn row_to_shelf_item(r: &rusqlite::Row<'_>) -> rusqlite::Result<BookshelfItem> {
    let source_id: String = r.get(0)?;
    let book_url: String = r.get(1)?;
    let is_local = BookKind::is_local_ref(Some(&source_id), Some(&book_url));
    let raw_state: String = r.get(12)?;
    let raw_err: Option<String> = r.get(13)?;
    let (cache_state, cache_error) = if is_local && raw_state == "failed" {
        ("ready".to_string(), None)
    } else {
        (raw_state, raw_err)
    };
    let alt_raw: Option<String> = r.get(15)?;
    let alternate_sources: Vec<SearchResult> = alt_raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let raw_kind: Option<String> = r.get(17)?;
    let book_kind = raw_kind
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| if is_local { "local".into() } else { "novel".into() });
    Ok(BookshelfItem {
        source_id,
        book_url,
        name: r.get(2)?,
        author: r.get(3)?,
        toc_url: r.get(4)?,
        cover_key: r.get(5)?,
        cover_url: r.get(6)?,
        chapter_index: r.get(7)?,
        scroll_position: r.get(8)?,
        last_read_at: r.get(9)?,
        cached_chapters: r.get(10)?,
        total_chapters: r.get(11)?,
        cache_state,
        cache_error,
        completed: r.get::<_, i64>(14)? != 0,
        alternate_sources,
        group_name: r.get(16)?,
        book_kind,
        position_ms: r.get(18)?,
        variable: r.get(19)?,
    })
}

impl Database {
    pub fn list_bookshelf(&self) -> DbResult<Vec<BookshelfItem>> {
        self.read(|db| {
            let sql = format!("{SHELF_SELECT} order by s.last_read_at desc");
            let mut stmt = db.prepare(&sql)?;
            let rows = stmt.query_map([], row_to_shelf_item)?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn get_shelf_book(&self, source_id: &str, book_url: &str) -> DbResult<Option<BookshelfItem>> {
        self.read(|db| {
            let sql = format!("{SHELF_SELECT} where s.source_id = ?1 and s.book_url = ?2");
            Ok(db.query_row(&sql, params![source_id, book_url], row_to_shelf_item).optional()?)
        })
    }

    pub fn get_shelf_book_by_url(&self, book_url: &str) -> DbResult<Option<BookshelfItem>> {
        self.read(|db| {
            let sql = format!("{SHELF_SELECT} where s.book_url = ?1 limit 1");
            Ok(db.query_row(&sql, params![book_url], row_to_shelf_item).optional()?)
        })
    }

    pub fn shelf_has_book(&self, source_id: &str, book_url: &str) -> DbResult<bool> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select 1 from book_shelf where source_id = ?1 and book_url = ?2",
                    params![source_id, book_url],
                    |_| Ok(()),
                )
                .optional()?
                .is_some())
        })
    }

    pub fn cache_book_name(&self, source_id: &str, book_url: &str) -> Option<String> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select name from book_shelf where source_id = ?1 and book_url = ?2",
                    params![source_id, book_url],
                    |r| r.get::<_, String>(0),
                )
                .optional()?)
        })
        .ok()
        .flatten()
    }

    pub fn save_bookshelf(
        &self,
        req: &BookshelfWriteRequest,
        cover: Option<(&str, &str, Option<&str>)>,
    ) -> DbResult<BookshelfItem> {
        let now = now_ms();
        let name = sanitize_book_name(&req.name);
        let name = if name.is_empty() { req.name.trim().to_string() } else { name };
        let cover_url = req
            .cover_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !is_self_cover_reference(s))
            .map(String::from);
        let alt_json = req
            .alternate_sources
            .as_ref()
            .and_then(|v| serde_json::to_string(v).ok());
        let group_name = req
            .group_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let source_payload: Option<String> = self
            .get_source(&req.source_id)
            .ok()
            .flatten()
            .map(|s| s.json);
        let book_kind = if BookKind::is_local_ref(Some(&req.source_id), Some(&req.book_url)) {
            Some("local".to_string())
        } else {
            BookKind::resolve_or_none(
                req.book_kind.as_deref(),
                Some(&req.book_url),
                source_payload.as_deref(),
            )
        };
        let cover_key = cover.map(|(k, _, _)| k.to_string());

        self.write(|db| {
            let tx = db.transaction()?;
            if let Some((ck, ct, fp)) = cover {
                tx.execute(
                    "insert into cover_cache(cache_key, content_type, file_path) values(?1, ?2, ?3)
                     on conflict(cache_key) do update set
                       content_type = excluded.content_type,
                       file_path = coalesce(nullif(excluded.file_path, ''), cover_cache.file_path)",
                    params![ck, ct, fp.unwrap_or("")],
                )?;
            }
            tx.execute(
                "insert into book_shelf(source_id, book_url, name, author, toc_url, cover_url, cover_key, last_read_at, completed, alternate_sources, group_name, book_kind)
                 values(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?10, ?11)
                 on conflict(source_id, book_url) do update set
                   name = excluded.name,
                   author = coalesce(excluded.author, book_shelf.author),
                   toc_url = case when excluded.toc_url <> '' then excluded.toc_url else book_shelf.toc_url end,
                   cover_url = coalesce(excluded.cover_url, book_shelf.cover_url),
                   cover_key = coalesce(book_shelf.cover_key, excluded.cover_key),
                   last_read_at = excluded.last_read_at,
                   alternate_sources = coalesce(excluded.alternate_sources, book_shelf.alternate_sources),
                   group_name = coalesce(excluded.group_name, book_shelf.group_name),
                   book_kind = coalesce(excluded.book_kind, book_shelf.book_kind)",
                params![
                    req.source_id,
                    req.book_url,
                    name,
                    req.author,
                    req.toc_url,
                    cover_url,
                    cover_key,
                    now,
                    alt_json,
                    group_name,
                    book_kind
                ],
            )?;
            tx.commit()?;
            Ok(())
        })?;
        self.get_shelf_book(&req.source_id, &req.book_url)?
            .ok_or_else(|| DbError::NotFound("bookshelf item".into()))
    }

    /// Update bookshelf info. Returns `(updated_item, orphan_old_cover_key)`.
    pub fn update_bookshelf_info(
        &self,
        req: &BookshelfInfoUpdateRequest,
        new_cover: Option<(&str, &str, Option<&str>)>,
    ) -> DbResult<(BookshelfItem, Option<String>)> {
        let existing = self
            .get_shelf_book(&req.source_id, &req.book_url)?
            .ok_or_else(|| DbError::NotFound("bookshelf item".into()))?;
        let name = sanitize_book_name(&req.name);
        let name = if name.is_empty() { existing.name.clone() } else { name };
        let author = req.author.clone().or(existing.author.clone());

        let (next_cover_url, mut next_cover_key) = match req.cover_url.as_deref() {
            None => (existing.cover_url.clone(), existing.cover_key.clone()),
            Some(s) if s.trim().is_empty() => (None, None),
            Some(s) => {
                let trimmed = s.trim();
                if is_self_cover_reference(trimmed) {
                    (existing.cover_url.clone(), existing.cover_key.clone())
                } else {
                    (Some(trimmed.to_string()), existing.cover_key.clone())
                }
            }
        };
        if let Some(explicit_key) = req.cover_key.as_deref() {
            let t = explicit_key.trim();
            next_cover_key = if t.is_empty() { None } else { Some(t.to_string()) };
        }
        if let Some((ck, _, _)) = new_cover {
            next_cover_key = Some(ck.to_string());
        }

        let alt_json = req
            .alternate_sources
            .as_ref()
            .and_then(|v| serde_json::to_string(v).ok())
            .or_else(|| {
                if existing.alternate_sources.is_empty() {
                    None
                } else {
                    serde_json::to_string(&existing.alternate_sources).ok()
                }
            });

        let group_name = match &req.group_name {
            Some(g) => {
                let t = g.trim();
                if t.is_empty() { None } else { Some(t.to_string()) }
            }
            None => existing.group_name.clone(),
        };

        let next_var = if let Some(cv) = &req.custom_variable {
            let mut map: HashMap<String, String> = existing
                .variable
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            if cv.is_empty() {
                map.remove(CUSTOM_VARIABLE_KEY);
            } else {
                map.insert(CUSTOM_VARIABLE_KEY.to_string(), cv.clone());
            }
            if map.is_empty() {
                None
            } else {
                serde_json::to_string(&map).ok()
            }
        } else {
            existing.variable.clone()
        };

        let orphan = self.write(|db| {
            let tx = db.transaction()?;
            if let Some((ck, ct, fp)) = new_cover {
                tx.execute(
                    "insert into cover_cache(cache_key, content_type, file_path) values(?1, ?2, ?3)
                     on conflict(cache_key) do update set
                       content_type = excluded.content_type,
                       file_path = coalesce(nullif(excluded.file_path, ''), cover_cache.file_path)",
                    params![ck, ct, fp.unwrap_or("")],
                )?;
            }
            tx.execute(
                "update book_shelf set name = ?1, author = ?2, cover_url = ?3, cover_key = ?4,
                 group_name = ?5, alternate_sources = ?6, variable = ?7
                 where source_id = ?8 and book_url = ?9",
                params![
                    name,
                    author,
                    next_cover_url,
                    next_cover_key,
                    group_name,
                    alt_json,
                    next_var,
                    req.source_id,
                    req.book_url
                ],
            )?;
            let mut orphan_key = None;
            if let Some(old_key) = existing.cover_key.as_deref() {
                if next_cover_key.as_deref() != Some(old_key) {
                    let used: bool = tx
                        .query_row(
                            "select 1 from book_shelf where cover_key = ?1 union select 1 from book_cover where cover_key = ?1 limit 1",
                            params![old_key],
                            |_| Ok(()),
                        )
                        .optional()?
                        .is_some();
                    if !used {
                        tx.execute("delete from cover_cache where cache_key = ?1", params![old_key])?;
                        orphan_key = Some(old_key.to_string());
                    }
                }
            }
            tx.commit()?;
            Ok(orphan_key)
        })?;

        let updated = self
            .get_shelf_book(&req.source_id, &req.book_url)?
            .ok_or_else(|| DbError::NotFound("bookshelf item".into()))?;
        Ok((updated, orphan))
    }

    pub fn set_bookshelf_completed(&self, source_id: &str, book_url: &str, completed: bool) -> DbResult<bool> {
        self.write(|db| {
            Ok(db.execute(
                "update book_shelf set completed = ?1 where source_id = ?2 and book_url = ?3",
                params![if completed { 1 } else { 0 }, source_id, book_url],
            )? > 0)
        })
    }

    pub fn set_book_kind_silently(&self, source_id: &str, book_url: &str, kind: &str) -> DbResult<()> {
        self.write(|db| {
            db.execute(
                "update book_shelf set book_kind = ?1 where source_id = ?2 and book_url = ?3",
                params![kind, source_id, book_url],
            )?;
            Ok(())
        })
    }

    pub fn get_book_kind(&self, source_id: &str, book_url: &str) -> String {
        self.raw_book_kind(source_id, book_url)
            .unwrap_or_else(|| {
                if BookKind::is_local_ref(Some(source_id), Some(book_url)) {
                    "local".to_string()
                } else {
                    "novel".to_string()
                }
            })
    }

    pub fn raw_book_kind(&self, source_id: &str, book_url: &str) -> Option<String> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select book_kind from book_shelf where source_id = ?1 and book_url = ?2",
                    params![source_id, book_url],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten()
                .filter(|s| !s.trim().is_empty()))
        })
        .ok()
        .flatten()
    }

    /// Removes a book from shelf & text caches (never deletes bookmarks).
    /// Hands off cover_key to book_cover if bookmarks exist; returns orphan cover_key if deletable.
    pub fn remove_bookshelf(&self, source_id: &str, book_url: &str) -> DbResult<Option<String>> {
        let now = now_ms();
        self.write(|db| {
            let tx = db.transaction()?;
            let info: Option<(String, Option<String>, Option<String>, String)> = tx
                .query_row(
                    "select name, author, cover_key, toc_url from book_shelf where source_id = ?1 and book_url = ?2",
                    params![source_id, book_url],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((book_name, book_author, cover_key, toc_url)) = info else {
                return Ok(None);
            };
            tx.execute("delete from book_shelf where source_id = ?1 and book_url = ?2", params![source_id, book_url])?;
            tx.execute("delete from reading_progress where source_id = ?1 and book_url = ?2", params![source_id, book_url])?;
            tx.execute("delete from book_content_cache where source_id = ?1 and book_url = ?2", params![source_id, book_url])?;
            tx.execute("delete from book_cache_status where source_id = ?1 and book_url = ?2", params![source_id, book_url])?;
            let pat = format!("%{book_url}%");
            tx.execute(
                "delete from book_toc_cache where source_id = ?1 and (toc_url = ?2 or toc_url = ?3 or toc_url like ?4)",
                params![source_id, toc_url, book_url, pat],
            )?;
            tx.execute("delete from book_chapter_index where source_id = ?1 and book_url = ?2", params![source_id, book_url])?;

            let mut orphan = None;
            if let Some(ck) = cover_key.as_deref().filter(|s| !s.is_empty()) {
                let norm_author = book_author.as_deref().map(str::trim).unwrap_or("");
                let has_bm: bool = tx
                    .query_row(
                        "select 1 from bookmark where book_name = ?1 and coalesce(book_author, '') = ?2 limit 1",
                        params![book_name, norm_author],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                if has_bm {
                    tx.execute(
                        "insert into book_cover(book_name, book_author, cover_key, missing_attempts, last_attempt_at, updated_at)
                         values(?1, ?2, ?3, 0, 0, ?4)
                         on conflict(book_name, book_author) do update set
                           cover_key = coalesce(book_cover.cover_key, excluded.cover_key),
                           updated_at = excluded.updated_at",
                        params![book_name, norm_author, ck, now],
                    )?;
                } else {
                    let still_used: bool = tx
                        .query_row(
                            "select 1 from book_shelf where cover_key = ?1 union select 1 from book_cover where cover_key = ?1 limit 1",
                            params![ck],
                            |_| Ok(()),
                        )
                        .optional()?
                        .is_some();
                    if !still_used {
                        tx.execute("delete from cover_cache where cache_key = ?1", params![ck])?;
                        orphan = Some(ck.to_string());
                    }
                }
            }
            tx.commit()?;
            Ok(orphan)
        })
    }

    pub fn switch_bookshelf(
        &self,
        old_source_id: &str,
        old_book_url: &str,
        req: &BookshelfWriteRequest,
        new_cover: Option<(&str, &str, Option<&str>)>,
        extra_alternates: Option<&[SearchResult]>,
    ) -> DbResult<(BookshelfItem, Option<String>)> {
        let old = self.get_shelf_book(old_source_id, old_book_url)?;
        let old_cover_key = old.as_ref().and_then(|o| o.cover_key.clone());
        let old_group = old.as_ref().and_then(|o| o.group_name.clone());

        let mut alts: Vec<SearchResult> = Vec::new();
        if let Some(o) = &old {
            alts.push(SearchResult {
                source_id: o.source_id.clone(),
                name: o.name.clone(),
                author: o.author.clone(),
                book_url: o.book_url.clone(),
                cover_url: o.cover_url.clone(),
                intro: None,
                book_kind: Some(o.book_kind.clone()),
            });
            alts.extend(o.alternate_sources.iter().cloned());
        }
        if let Some(extra) = extra_alternates {
            alts.extend(extra.iter().cloned());
        }
        if let Some(req_alts) = &req.alternate_sources {
            alts.extend(req_alts.iter().cloned());
        }
        let mut seen = HashSet::new();
        seen.insert(format!("{}\0{}", req.source_id, req.book_url));
        alts.retain(|a| seen.insert(format!("{}\0{}", a.source_id, a.book_url)));

        let mut new_req = req.clone();
        new_req.alternate_sources = Some(alts);
        if new_req.group_name.is_none() {
            new_req.group_name = old_group;
        }

        let effective_cover_owned: Option<(String, String, Option<String>)> = match new_cover {
            Some((k, ct, fp)) => Some((k.to_string(), ct.to_string(), fp.map(String::from))),
            None => old_cover_key.as_deref().map(|k| {
                let ct = self
                    .cover_content_type(k)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "image/*".to_string());
                let fp = self.cover_file_path(k).ok().flatten();
                (k.to_string(), ct, fp)
            }),
        };
        let cover_ref = effective_cover_owned
            .as_ref()
            .map(|(k, ct, fp)| (k.as_str(), ct.as_str(), fp.as_deref()));

        let item = self.save_bookshelf(&new_req, cover_ref)?;
        let orphan = if old_source_id != req.source_id || old_book_url != req.book_url {
            self.remove_bookshelf(old_source_id, old_book_url)?
        } else {
            None
        };
        Ok((item, orphan))
    }

    pub fn batch_bookshelf_operation(&self, req: &BookshelfBatchRequest) -> DbResult<(usize, Vec<String>)> {
        let mut affected = 0usize;
        let mut orphan_covers = Vec::new();
        for item in &req.items {
            match req.action.as_str() {
                "move_group" => {
                    let g = req
                        .target_group
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if self.update_book_group(&item.source_id, &item.book_url, g)? {
                        affected += 1;
                    }
                }
                "mark_completed" => {
                    let done = req.completed.unwrap_or(true);
                    if self.set_bookshelf_completed(&item.source_id, &item.book_url, done)? {
                        affected += 1;
                    }
                }
                "delete" => {
                    if self.shelf_has_book(&item.source_id, &item.book_url)? {
                        if let Some(ck) = self.remove_bookshelf(&item.source_id, &item.book_url)? {
                            orphan_covers.push(ck);
                        }
                        affected += 1;
                    }
                }
                _ => return Err(DbError::Invalid("无效的批量操作".into())),
            }
        }
        Ok((affected, orphan_covers))
    }

    // ==================== Bookshelf Groups ====================

    pub fn list_book_groups(&self) -> DbResult<Vec<BookGroup>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select g.id, g.name, g.sort_order, g.is_private, count(s.book_url)
                 from book_group g
                 left join book_shelf s on s.group_name = g.name collate nocase
                 group by g.id, g.name, g.sort_order, g.is_private
                 order by g.sort_order asc, g.id asc",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(BookGroup {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    sort_order: r.get(2)?,
                    is_private: r.get::<_, i64>(3)? != 0,
                    book_count: r.get(4)?,
                })
            })?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn get_book_group(&self, name: &str) -> DbResult<Option<BookGroup>> {
        let n = name.trim();
        self.read(|db| {
            Ok(db
                .query_row(
                    "select g.id, g.name, g.sort_order, g.is_private, count(s.book_url)
                     from book_group g
                     left join book_shelf s on s.group_name = g.name collate nocase
                     where g.name = ?1 collate nocase
                     group by g.id, g.name, g.sort_order, g.is_private",
                    params![n],
                    |r| {
                        Ok(BookGroup {
                            id: r.get(0)?,
                            name: r.get(1)?,
                            sort_order: r.get(2)?,
                            is_private: r.get::<_, i64>(3)? != 0,
                            book_count: r.get(4)?,
                        })
                    },
                )
                .optional()?)
        })
    }

    pub fn create_book_group(&self, name: &str, is_private: bool) -> DbResult<BookGroup> {
        let n = name.trim();
        if n.is_empty() {
            return Err(DbError::Invalid("分组名称不能为空".into()));
        }
        let now = now_ms();
        self.write(|db| {
            let exists: bool = db
                .query_row("select 1 from book_group where name = ?1 collate nocase", params![n], |_| Ok(()))
                .optional()?
                .is_some();
            if exists {
                return Err(DbError::AlreadyExists(n.to_string()));
            }
            let next_order: i32 = db
                .query_row("select coalesce(max(sort_order), 0) + 1 from book_group", [], |r| r.get(0))?;
            db.execute(
                "insert into book_group(name, sort_order, is_private, created_at) values(?1, ?2, ?3, ?4)",
                params![n, next_order, if is_private { 1 } else { 0 }, now],
            )?;
            Ok(())
        })?;
        self.get_book_group(n)?
            .ok_or_else(|| DbError::NotFound("book_group".into()))
    }

    pub fn update_book_group_privacy(&self, name: &str, is_private: bool) -> DbResult<BookGroup> {
        let n = name.trim();
        let changed = self.write(|db| {
            Ok(db.execute(
                "update book_group set is_private = ?1 where name = ?2 collate nocase",
                params![if is_private { 1 } else { 0 }, n],
            )?)
        })?;
        if changed == 0 {
            return Err(DbError::NotFound(n.to_string()));
        }
        self.get_book_group(n)?
            .ok_or_else(|| DbError::NotFound(n.to_string()))
    }

    pub fn rename_book_group(&self, old_name: &str, new_name: &str) -> DbResult<BookGroup> {
        let old_n = old_name.trim();
        let new_n = new_name.trim();
        if old_n.is_empty() || new_n.is_empty() {
            return Err(DbError::Invalid("分组名称不能为空".into()));
        }
        self.write(|db| {
            let tx = db.transaction()?;
            let updated = tx.execute(
                "update book_group set name = ?1 where name = ?2 collate nocase",
                params![new_n, old_n],
            )?;
            if updated == 0 {
                return Err(DbError::NotFound(old_n.to_string()));
            }
            tx.execute(
                "update book_shelf set group_name = ?1 where group_name = ?2 collate nocase",
                params![new_n, old_n],
            )?;
            tx.commit()?;
            Ok(())
        })?;
        self.get_book_group(new_n)?
            .ok_or_else(|| DbError::NotFound(new_n.to_string()))
    }

    pub fn delete_book_group(&self, name: &str) -> DbResult<bool> {
        let n = name.trim();
        self.write(|db| {
            let tx = db.transaction()?;
            tx.execute(
                "update book_shelf set group_name = null where group_name = ?1 collate nocase",
                params![n],
            )?;
            let deleted = tx.execute("delete from book_group where name = ?1 collate nocase", params![n])?;
            tx.commit()?;
            Ok(deleted > 0)
        })
    }

    pub fn update_book_groups_order(&self, group_names: &[String]) -> DbResult<()> {
        self.write(|db| {
            let tx = db.transaction()?;
            {
                let mut stmt = tx.prepare("update book_group set sort_order = ?1 where name = ?2 collate nocase")?;
                for (i, name) in group_names.iter().enumerate() {
                    stmt.execute(params![(i + 1) as i32, name.trim()])?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn update_book_group(&self, source_id: &str, book_url: &str, group_name: Option<&str>) -> DbResult<bool> {
        let g = group_name.map(str::trim).filter(|s| !s.is_empty());
        self.write(|db| {
            Ok(db.execute(
                "update book_shelf set group_name = ?1 where source_id = ?2 and book_url = ?3",
                params![g, source_id, book_url],
            )? > 0)
        })
    }

    // ==================== Local Books ====================

    pub fn import_local_book(
        &self,
        book_id: &str,
        parsed: &ParsedLocalBook,
        cover: Option<(&str, &str, Option<&str>)>,
    ) -> DbResult<BookshelfItem> {
        let now = now_ms();
        let book_url = format!("local://{book_id}");
        let toc_url = format!("local://{book_id}/toc");
        let title = sanitize_book_name(&parsed.title);
        let title = if title.is_empty() { parsed.title.clone() } else { title };
        let cover_key = cover.map(|(k, _, _)| k.to_string());

        self.write(|db| {
            let tx = db.transaction()?;
            if let Some((ck, ct, fp)) = cover {
                tx.execute(
                    "insert into cover_cache(cache_key, content_type, file_path) values(?1, ?2, ?3)
                     on conflict(cache_key) do update set
                       content_type = excluded.content_type,
                       file_path = coalesce(nullif(excluded.file_path, ''), cover_cache.file_path)",
                    params![ck, ct, fp.unwrap_or("")],
                )?;
            }
            tx.execute(
                "insert into book_shelf(source_id, book_url, name, author, toc_url, cover_url, cover_key, last_read_at, completed, book_kind)
                 values(?1, ?2, ?3, ?4, ?5, null, ?6, ?7, 0, 'local')
                 on conflict(source_id, book_url) do update set
                   name = excluded.name,
                   author = coalesce(excluded.author, book_shelf.author),
                   toc_url = excluded.toc_url,
                   cover_key = coalesce(excluded.cover_key, book_shelf.cover_key),
                   last_read_at = excluded.last_read_at,
                   book_kind = 'local'",
                params![LOC_BOOK_SOURCE_ID, book_url, title, parsed.author, toc_url, cover_key, now],
            )?;
            write_local_book_caches(&tx, book_id, parsed, now)?;
            tx.commit()?;
            Ok(())
        })?;
        self.get_shelf_book(LOC_BOOK_SOURCE_ID, &book_url)?
            .ok_or_else(|| DbError::NotFound("local book".into()))
    }

    pub fn replace_local_book_cache(&self, book_id: &str, parsed: &ParsedLocalBook) -> DbResult<i32> {
        let book_url = format!("local://{book_id}");
        if !self.shelf_has_book(LOC_BOOK_SOURCE_ID, &book_url)? {
            return Ok(0);
        }
        let now = now_ms();
        self.write(|db| {
            let tx = db.transaction()?;
            let n = write_local_book_caches(&tx, book_id, parsed, now)?;
            tx.commit()?;
            Ok(n)
        })
    }

    // ==================== Bookmarks ====================

    pub fn list_all_bookmarks(&self) -> DbResult<Vec<Bookmark>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select id, book_name, book_author, chapter_index, chapter_name, chapter_pos, book_text, content, created_at
                 from bookmark order by created_at desc, id desc",
            )?;
            let rows = stmt.query_map([], row_to_bookmark)?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn list_bookmarks(&self, book_name: &str, book_author: Option<&str>) -> DbResult<Vec<Bookmark>> {
        let author = book_author.map(str::trim).unwrap_or("");
        self.read(|db| {
            let mut stmt = db.prepare(
                "select id, book_name, book_author, chapter_index, chapter_name, chapter_pos, book_text, content, created_at
                 from bookmark
                 where book_name = ?1 and coalesce(book_author, '') = ?2
                 order by chapter_index asc, chapter_pos asc, created_at asc",
            )?;
            let rows = stmt.query_map(params![book_name, author], row_to_bookmark)?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn count_bookmarks(&self, book_name: &str, book_author: Option<&str>) -> DbResult<i32> {
        let author = book_author.map(str::trim).unwrap_or("");
        self.read(|db| {
            Ok(db.query_row(
                "select count(*) from bookmark where book_name = ?1 and coalesce(book_author, '') = ?2",
                params![book_name, author],
                |r| r.get(0),
            )?)
        })
    }

    pub fn save_bookmark(&self, req: &BookmarkSaveRequest) -> DbResult<Bookmark> {
        let book_name = req.book_name.trim();
        if book_name.is_empty() {
            return Err(DbError::Invalid("书名不能为空".into()));
        }
        let author_opt = req.book_author.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let author_norm = author_opt.unwrap_or("");
        let now = now_ms();
        self.write(|db| {
            let updated = db.execute(
                "update bookmark set chapter_name = coalesce(?1, chapter_name),
                 book_text = coalesce(?2, book_text), content = coalesce(?3, content), created_at = ?4
                 where book_name = ?5 and coalesce(book_author, '') = ?6 and chapter_index = ?7 and chapter_pos = ?8",
                params![
                    req.chapter_name,
                    req.book_text,
                    req.content,
                    now,
                    book_name,
                    author_norm,
                    req.chapter_index,
                    req.chapter_pos
                ],
            )?;
            if updated == 0 {
                db.execute(
                    "insert into bookmark(book_name, book_author, chapter_index, chapter_name, chapter_pos, book_text, content, created_at)
                     values(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        book_name,
                        author_opt,
                        req.chapter_index,
                        req.chapter_name,
                        req.chapter_pos,
                        req.book_text,
                        req.content,
                        now
                    ],
                )?;
            }
            let bm = db.query_row(
                "select id, book_name, book_author, chapter_index, chapter_name, chapter_pos, book_text, content, created_at
                 from bookmark
                 where book_name = ?1 and coalesce(book_author, '') = ?2 and chapter_index = ?3 and chapter_pos = ?4
                 order by id desc limit 1",
                params![book_name, author_norm, req.chapter_index, req.chapter_pos],
                row_to_bookmark,
            )?;
            Ok(bm)
        })
    }

    pub fn update_bookmark(&self, id: i64, req: &BookmarkUpdateRequest) -> DbResult<Option<Bookmark>> {
        self.write(|db| {
            let n = db.execute(
                "update bookmark set book_text = coalesce(?1, book_text), content = coalesce(?2, content) where id = ?3",
                params![req.book_text, req.content, id],
            )?;
            if n == 0 {
                return Ok(None);
            }
            Ok(db
                .query_row(
                    "select id, book_name, book_author, chapter_index, chapter_name, chapter_pos, book_text, content, created_at
                     from bookmark where id = ?1",
                    params![id],
                    row_to_bookmark,
                )
                .optional()?)
        })
    }

    pub fn delete_bookmark(&self, id: i64) -> DbResult<bool> {
        self.write(|db| Ok(db.execute("delete from bookmark where id = ?1", params![id])? > 0))
    }

    pub fn delete_bookmarks(&self, ids: &[i64]) -> DbResult<i32> {
        if ids.is_empty() {
            return Ok(0);
        }
        self.write(|db| {
            let tx = db.transaction()?;
            let mut n = 0i32;
            for chunk in ids.chunks(200) {
                let ph: Vec<String> = (1..=chunk.len()).map(|i| format!("?{i}")).collect();
                let sql = format!("delete from bookmark where id in ({})", ph.join(","));
                n += tx.execute(&sql, params_from_iter(chunk.iter()))? as i32;
            }
            tx.commit()?;
            Ok(n)
        })
    }

    pub fn delete_bookmarks_by_books(&self, books: &[BookmarkBookKey]) -> DbResult<i32> {
        if books.is_empty() {
            return Ok(0);
        }
        self.write(|db| {
            let tx = db.transaction()?;
            let mut n = 0i32;
            for b in books {
                let author = b.book_author.as_deref().map(str::trim).unwrap_or("");
                n += tx.execute(
                    "delete from bookmark where book_name = ?1 and coalesce(book_author, '') = ?2",
                    params![b.book_name.trim(), author],
                )? as i32;
            }
            tx.commit()?;
            Ok(n)
        })
    }

    pub fn list_bookmark_books(&self) -> DbResult<Vec<BookmarkBook>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select b.book_name,
                        nullif(coalesce(b.book_author, ''), '') as author,
                        count(*) as cnt,
                        max(b.created_at) as last_at,
                        (select s.cover_key from book_shelf s
                         where s.name = b.book_name and coalesce(s.author, '') = coalesce(b.book_author, '')
                           and s.cover_key is not null and s.cover_key <> ''
                         order by s.last_read_at desc limit 1) as shelf_ck,
                        (select s.cover_url from book_shelf s
                         where s.name = b.book_name and coalesce(s.author, '') = coalesce(b.book_author, '')
                           and s.cover_url is not null and s.cover_url <> ''
                         order by s.last_read_at desc limit 1) as shelf_cu,
                        bc.cover_key as reg_ck,
                        coalesce(bc.missing_attempts, 0) as attempts
                 from bookmark b
                 left join book_cover bc
                   on bc.book_name = b.book_name and bc.book_author = coalesce(b.book_author, '')
                 group by b.book_name, coalesce(b.book_author, '')
                 order by last_at desc, b.book_name asc",
            )?;
            let rows = stmt.query_map([], |r| {
                let shelf_ck: Option<String> = r.get(4)?;
                let shelf_cu: Option<String> = r.get(5)?;
                let reg_ck: Option<String> = r.get(6)?;
                let attempts: i32 = r.get(7)?;
                let effective_ck = shelf_ck.clone().or(reg_ck);
                let cover_missing = effective_ck.is_none() && attempts >= COVER_MISSING_LIMIT;
                Ok(BookmarkBook {
                    book_name: r.get(0)?,
                    book_author: r.get(1)?,
                    count: r.get(2)?,
                    last_created_at: r.get(3)?,
                    cover_key: effective_ck,
                    cover_url: shelf_cu,
                    cover_missing,
                    cover_attempts: attempts,
                })
            })?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn book_key_of_bookmark(&self, id: i64) -> DbResult<Option<BookmarkBookKey>> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select book_name, book_author from bookmark where id = ?1",
                    params![id],
                    |r| Ok(BookmarkBookKey { book_name: r.get(0)?, book_author: r.get(1)? }),
                )
                .optional()?)
        })
    }

    pub fn book_keys_of_bookmarks(&self, ids: &[i64]) -> DbResult<Vec<BookmarkBookKey>> {
        let mut out = Vec::new();
        for &id in ids {
            if let Some(k) = self.book_key_of_bookmark(id)? {
                out.push(k);
            }
        }
        Ok(out)
    }

    pub fn import_bookmarks(&self, entries: &[BackupBookmarkEntry]) -> DbResult<i32> {
        let mut added = 0i32;
        for e in entries {
            let name = e.book_name.trim();
            if name.is_empty() { continue; }
            let author_norm = e.book_author.as_deref().map(str::trim).unwrap_or("");
            let existed = self.read(|db| {
                Ok(db
                    .query_row(
                        "select 1 from bookmark where book_name = ?1 and coalesce(book_author,'') = ?2 and chapter_index = ?3 and chapter_pos = ?4",
                        params![name, author_norm, e.chapter_index, e.chapter_pos],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some())
            })?;
            let req = BookmarkSaveRequest {
                book_name: name.to_string(),
                book_author: e.book_author.clone(),
                chapter_index: e.chapter_index,
                chapter_name: e.chapter_name.clone(),
                chapter_pos: e.chapter_pos,
                book_text: e.book_text.clone(),
                content: e.content.clone(),
            };
            let saved = self.save_bookmark(&req)?;
            if e.time > 0 {
                let _ = self.write(|db| {
                    db.execute("update bookmark set created_at = ?1 where id = ?2", params![e.time, saved.id])?;
                    Ok(())
                });
            }
            if !existed { added += 1; }
        }
        Ok(added)
    }

    // ==================== Reading Progress ====================

    pub fn save_progress(&self, p: &ReadingProgress) -> DbResult<ReadingProgress> {
        let now = if p.updated_at > 0 { p.updated_at } else { now_ms() };
        self.write(|db| {
            let tx = db.transaction()?;
            tx.execute(
                "insert into reading_progress(source_id, book_url, chapter_url, chapter_index, updated_at, scroll_position, position_ms)
                 values(?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 on conflict(source_id, book_url) do update set
                   chapter_url = excluded.chapter_url,
                   chapter_index = excluded.chapter_index,
                   updated_at = excluded.updated_at,
                   scroll_position = excluded.scroll_position,
                   position_ms = coalesce(excluded.position_ms, reading_progress.position_ms)",
                params![
                    p.source_id,
                    p.book_url,
                    p.chapter_url,
                    p.chapter_index,
                    now,
                    p.scroll_position,
                    p.position_ms
                ],
            )?;
            tx.execute(
                "update book_shelf set last_read_at = ?1 where source_id = ?2 and book_url = ?3",
                params![now, p.source_id, p.book_url],
            )?;
            tx.commit()?;
            Ok(())
        })?;
        let mut out = p.clone();
        out.updated_at = now;
        Ok(out)
    }

    pub fn get_progress(&self, source_id: &str, book_url: &str) -> DbResult<Option<ReadingProgress>> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select p.source_id, p.book_url, p.chapter_url, p.chapter_index, p.scroll_position, p.updated_at, p.position_ms, s.book_kind
                     from reading_progress p
                     left join book_shelf s on s.source_id = p.source_id and s.book_url = p.book_url
                     where p.source_id = ?1 and p.book_url = ?2",
                    params![source_id, book_url],
                    |r| {
                        Ok(ReadingProgress {
                            source_id: r.get(0)?,
                            book_url: r.get(1)?,
                            chapter_url: r.get(2)?,
                            chapter_index: r.get(3)?,
                            scroll_position: r.get(4)?,
                            updated_at: r.get(5)?,
                            chapter_title: None,
                            position_ms: r.get(6)?,
                            book_kind: r.get(7)?,
                        })
                    },
                )
                .optional()?)
        })
    }

    pub fn list_reading_anchors(&self) -> DbResult<HashMap<(String, String), ReadingProgress>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select source_id, book_url, chapter_url, chapter_index, scroll_position, updated_at, position_ms
                 from reading_progress",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(ReadingProgress {
                    source_id: r.get(0)?,
                    book_url: r.get(1)?,
                    chapter_url: r.get(2)?,
                    chapter_index: r.get(3)?,
                    scroll_position: r.get(4)?,
                    updated_at: r.get(5)?,
                    chapter_title: None,
                    position_ms: r.get(6)?,
                    book_kind: None,
                })
            })?;
            let mut map = HashMap::new();
            for r in rows {
                let p = r?;
                map.insert((p.source_id.clone(), p.book_url.clone()), p);
            }
            Ok(map)
        })
    }

    // ==================== Book Variables ====================

    pub fn get_book_variable(&self, source_id: &str, book_url: &str) -> DbResult<Option<String>> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select variable from book_shelf where source_id = ?1 and book_url = ?2",
                    params![source_id, book_url],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten()
                .filter(|s| !s.trim().is_empty()))
        })
    }

    pub fn get_book_variables(&self, source_id: &str, book_url: &str) -> HashMap<String, String> {
        self.get_book_variable(source_id, book_url)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<HashMap<String, String>>(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_book_variables(
        &self,
        source_id: &str,
        book_url: &str,
        vars: &HashMap<String, String>,
    ) -> DbResult<()> {
        let json_val: Option<String> = if vars.is_empty() {
            None
        } else {
            serde_json::to_string(vars).ok()
        };
        self.write(|db| {
            db.execute(
                "update book_shelf set variable = ?1 where source_id = ?2 and book_url = ?3",
                params![json_val, source_id, book_url],
            )?;
            Ok(())
        })
    }

    pub fn save_custom_variable(&self, source_id: &str, book_url: &str, value: &str) -> DbResult<()> {
        let mut vars = self.get_book_variables(source_id, book_url);
        if value.is_empty() {
            vars.remove(CUSTOM_VARIABLE_KEY);
        } else {
            vars.insert(CUSTOM_VARIABLE_KEY.to_string(), value.to_string());
        }
        self.save_book_variables(source_id, book_url, &vars)
    }

    // ==================== Backup Import Helpers ====================

    pub fn import_library(&self, entries: &[BackupShelfEntry]) -> DbResult<LibraryImportResult> {
        let now = now_ms();
        self.write(|db| {
            let tx = db.transaction()?;
            let mut imported = 0i32;
            let mut updated = 0i32;
            let mut progress = 0i32;
            for e in entries {
                let exists: bool = tx
                    .query_row(
                        "select 1 from book_shelf where source_id = ?1 and book_url = ?2",
                        params![e.source_id, e.book_url],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                let last_read = if e.read_at > 0 { e.read_at } else { now };
                let clean_name = sanitize_book_name(&e.name);
                let final_name = if clean_name.is_empty() { e.name.clone() } else { clean_name };
                tx.execute(
                    "insert into book_shelf(source_id, book_url, name, author, toc_url, cover_url, cover_key, last_read_at, completed, group_name, book_kind, variable)
                     values(?1, ?2, ?3, ?4, ?5, ?6, null, ?7, ?8, ?9, ?10, ?11)
                     on conflict(source_id, book_url) do update set
                       name = excluded.name,
                       author = coalesce(excluded.author, book_shelf.author),
                       toc_url = case when excluded.toc_url <> '' then excluded.toc_url else book_shelf.toc_url end,
                       cover_url = coalesce(excluded.cover_url, book_shelf.cover_url),
                       last_read_at = max(book_shelf.last_read_at, excluded.last_read_at),
                       completed = book_shelf.completed,
                       group_name = coalesce(book_shelf.group_name, excluded.group_name),
                       book_kind = coalesce(excluded.book_kind, book_shelf.book_kind),
                       variable = coalesce(book_shelf.variable, excluded.variable)",
                    params![
                        e.source_id,
                        e.book_url,
                        final_name,
                        e.author,
                        e.toc_url,
                        e.cover_url,
                        last_read,
                        if e.completed { 1 } else { 0 },
                        e.group_name,
                        e.book_kind,
                        e.variable
                    ],
                )?;
                if exists { updated += 1; } else { imported += 1; }

                if e.chapter_index > 0 || (e.book_kind.as_deref() == Some("audio") && e.chapter_pos > 0) {
                    let pos_ms = if e.book_kind.as_deref() == Some("audio") && e.chapter_pos > 0 {
                        Some(e.chapter_pos as i64)
                    } else {
                        None
                    };
                    let changed = tx.execute(
                        "insert into reading_progress(source_id, book_url, chapter_url, chapter_index, updated_at, scroll_position, position_ms)
                         values(?1, ?2, '', ?3, ?4, 0.0, ?5)
                         on conflict(source_id, book_url) do update set
                           chapter_index = excluded.chapter_index,
                           updated_at = excluded.updated_at,
                           position_ms = coalesce(excluded.position_ms, reading_progress.position_ms)
                         where excluded.updated_at >= reading_progress.updated_at",
                        params![e.source_id, e.book_url, e.chapter_index, last_read, pos_ms],
                    )?;
                    if changed > 0 { progress += 1; }
                }
            }
            tx.commit()?;
            Ok(LibraryImportResult { imported, updated, progress })
        })
    }

    pub fn import_book_groups(
        &self,
        groups: &[BackupGroupEntry],
        shelf: &[BackupShelfEntry],
    ) -> DbResult<GroupImportResult> {
        let now = now_ms();
        self.write(|db| {
            let tx = db.transaction()?;
            let mut existing_ci: HashMap<String, String> = HashMap::new();
            {
                let mut stmt = tx.prepare("select name from book_group")?;
                for r in stmt.query_map([], |r| r.get::<_, String>(0))? {
                    let n = r?;
                    existing_ci.insert(n.to_lowercase(), n);
                }
            }
            let mut created = 0i32;
            for g in groups {
                if g.built_in { continue; }
                let n = g.group_name.trim();
                if n.is_empty() { continue; }
                let low = n.to_lowercase();
                if !existing_ci.contains_key(&low) {
                    tx.execute(
                        "insert or ignore into book_group(name, sort_order, is_private, created_at) values(?1, ?2, ?3, ?4)",
                        params![n, g.order, if g.is_private { 1 } else { 0 }, now],
                    )?;
                    existing_ci.insert(low, n.to_string());
                    created += 1;
                }
            }
            let mut assigned = 0i32;
            for entry in shelf {
                if let Some(gn) = entry.group_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let canonical = existing_ci
                        .get(&gn.to_lowercase())
                        .cloned()
                        .unwrap_or_else(|| gn.to_string());
                    let n = tx.execute(
                        "update book_shelf set group_name = ?1
                         where source_id = ?2 and book_url = ?3
                           and (group_name is null or trim(group_name) = '')",
                        params![canonical, entry.source_id, entry.book_url],
                    )?;
                    assigned += n as i32;
                }
            }
            tx.commit()?;
            Ok(GroupImportResult { created, assigned })
        })
    }
}

fn write_local_book_caches(
    tx: &Connection,
    book_id: &str,
    parsed: &ParsedLocalBook,
    now: i64,
) -> DbResult<i32> {
    let book_url = format!("local://{book_id}");
    let toc_url = format!("local://{book_id}/toc");
    let chapters: Vec<Chapter> = parsed
        .chapters
        .iter()
        .enumerate()
        .map(|(i, (t, _))| Chapter {
            index: i as i32,
            title: t.clone(),
            url: format!("local://{book_id}/chapter_{}", i + 1),
        })
        .collect();
    let toc_json = serde_json::to_string(&chapters).unwrap_or_else(|_| "[]".into());
    for key in [&toc_url, &book_url] {
        tx.execute(
            "insert into book_toc_cache(source_id, toc_url, chapters_json, updated_at)
             values(?1, ?2, ?3, ?4)
             on conflict(source_id, toc_url) do update set
               chapters_json = excluded.chapters_json,
               updated_at = excluded.updated_at",
            params![LOC_BOOK_SOURCE_ID, key, toc_json, now],
        )?;
    }
    replace_chapter_index(tx, LOC_BOOK_SOURCE_ID, &book_url, &chapters)?;
    tx.execute(
        "delete from book_content_cache where source_id = ?1 and book_url = ?2",
        params![LOC_BOOK_SOURCE_ID, book_url],
    )?;
    {
        let mut stmt = tx.prepare(
            "insert into book_content_cache(source_id, book_url, chapter_url, title, content, cached_at, raw_title, raw_content)
             values(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for (i, (title, content)) in parsed.chapters.iter().enumerate() {
            let ch_url = format!("local://{book_id}/chapter_{}", i + 1);
            stmt.execute(params![
                LOC_BOOK_SOURCE_ID,
                book_url,
                ch_url,
                title,
                content,
                now,
                title,
                content
            ])?;
        }
    }
    let total = parsed.chapters.len() as i32;
    tx.execute(
        "insert into book_cache_status(source_id, book_url, total_chapters, cached_chapters, state, last_error, updated_at)
         values(?1, ?2, ?3, ?3, 'ready', null, ?4)
         on conflict(source_id, book_url) do update set
           total_chapters = excluded.total_chapters,
           cached_chapters = excluded.cached_chapters,
           state = 'ready',
           last_error = null,
           updated_at = excluded.updated_at",
        params![LOC_BOOK_SOURCE_ID, book_url, total, now],
    )?;
    Ok(total)
}

fn row_to_bookmark(r: &rusqlite::Row<'_>) -> rusqlite::Result<Bookmark> {
    Ok(Bookmark {
        id: r.get(0)?,
        book_name: r.get(1)?,
        book_author: r.get(2)?,
        chapter_index: r.get(3)?,
        chapter_name: r.get(4)?,
        chapter_pos: r.get(5)?,
        book_text: r.get(6)?,
        content: r.get(7)?,
        created_at: r.get(8)?,
    })
}
