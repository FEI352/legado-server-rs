use super::{build_search_snippet, now_ms, Database, DbResult};
use crate::book_kind::BookKind;
use crate::models::{
    CachedBookRequest, Chapter, ChapterContent, OrphanCachePurgeResponse, SearchHit, SearchResponse,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};

impl Database {
    pub fn sum_book_content_bytes(&self) -> DbResult<i64> {
        self.read(|db| {
            Ok(db.query_row(
                "select coalesce(sum(length(cast(content as blob))), 0) from book_content_cache",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        })
    }

    pub fn get_toc_cache(&self, source_id: &str, toc_url: &str) -> DbResult<Option<Vec<Chapter>>> {
        Ok(self.get_toc_cache_with_age(source_id, toc_url)?.map(|(chs, _)| chs))
    }

    pub fn get_toc_cache_with_age(&self, source_id: &str, toc_url: &str) -> DbResult<Option<(Vec<Chapter>, i64)>> {
        let row: Option<(String, i64)> = self.read(|db| {
            Ok(db
                .query_row(
                    "select chapters_json, updated_at from book_toc_cache where source_id = ?1 and toc_url = ?2",
                    params![source_id, toc_url],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                )
                .optional()?)
        })?;
        let Some((raw, updated_at)) = row else {
            return Ok(None);
        };
        let Some(chs) = serde_json::from_str::<Vec<Chapter>>(&raw).ok() else {
            return Ok(None);
        };
        let age_ms = (now_ms() - updated_at).max(0);
        Ok(Some((chs, age_ms)))
    }

    pub fn save_toc_cache(&self, source_id: &str, toc_url: &str, chapters: &[Chapter]) -> DbResult<()> {
        let now = now_ms();
        let json = serde_json::to_string(chapters).unwrap_or_else(|_| "[]".into());
        self.write(|db| {
            let tx = db.transaction()?;
            tx.execute(
                "insert into book_toc_cache(source_id, toc_url, chapters_json, updated_at)
                 values(?1, ?2, ?3, ?4)
                 on conflict(source_id, toc_url) do update set
                   chapters_json = excluded.chapters_json,
                   updated_at = excluded.updated_at",
                params![source_id, toc_url, json, now],
            )?;
            if let Some(book_url) = resolve_shelf_book_url(&tx, source_id, toc_url)? {
                replace_chapter_index(&tx, source_id, &book_url, chapters)?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn sync_shelf_toc_total(&self, source_id: &str, toc_url: &str, total: i32) -> DbResult<()> {
        if total <= 0 {
            return Ok(());
        }
        let now = now_ms();
        self.write(|db| {
            let Some(book_url) = resolve_shelf_book_url(db, source_id, toc_url)? else {
                return Ok(());
            };
            db.execute(
                "update book_cache_status
                 set total_chapters = case when total_chapters < ?1 then ?1 else total_chapters end,
                     updated_at = ?2
                 where source_id = ?3 and book_url = ?4",
                params![total, now, source_id, book_url],
            )?;
            Ok(())
        })
    }

    pub fn get_chapter_title(&self, source_id: &str, book_url: &str, chapter_url: &str) -> DbResult<Option<String>> {
        self.read(|db| {
            if let Some(t) = db
                .query_row(
                    "select title from book_chapter_index where source_id = ?1 and book_url = ?2 and chapter_url = ?3",
                    params![source_id, book_url, chapter_url],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                return Ok(Some(t));
            }
            let pat = format!("%{book_url}%");
            let mut stmt = db.prepare(
                "select chapters_json from book_toc_cache
                 where source_id = ?1 and (toc_url = ?2 or toc_url like ?3)
                 order by updated_at desc limit 5",
            )?;
            let rows = stmt.query_map(params![source_id, book_url, pat], |r| r.get::<_, String>(0))?;
            for r in rows {
                if let Ok(chs) = serde_json::from_str::<Vec<Chapter>>(&r?) {
                    if let Some(ch) = chs.into_iter().find(|c| c.url == chapter_url) {
                        return Ok(Some(ch.title));
                    }
                }
            }
            Ok(None)
        })
    }

    pub fn cache_chapter_title(
        &self,
        source_id: &str,
        book_url: &str,
        chapter_url: &str,
        chapter_index: i32,
    ) -> Option<String> {
        let try_toc = |toc_url: &str| -> Option<String> {
            let chs = self.get_toc_cache(source_id, toc_url).ok().flatten()?;
            if let Some(c) = chs.iter().find(|c| c.url == chapter_url) {
                return Some(c.title.clone());
            }
            if chapter_index >= 0 {
                if let Some(c) = chs.get(chapter_index as usize) {
                    return Some(c.title.clone());
                }
            }
            None
        };
        if let Some(t) = try_toc(book_url) {
            return Some(t);
        }
        let alt = format!("{book_url}/toc");
        if let Some(t) = try_toc(&alt) {
            return Some(t);
        }
        if let Ok(Some(shelf_toc)) = self.read(|db| {
            Ok(db
                .query_row(
                    "select toc_url from book_shelf where source_id = ?1 and book_url = ?2",
                    params![source_id, book_url],
                    |r| r.get::<_, String>(0),
                )
                .optional()?)
        }) {
            if let Some(t) = try_toc(&shelf_toc) {
                return Some(t);
            }
        }
        self.get_chapter_title(source_id, book_url, chapter_url).ok().flatten()
    }

    pub fn cached_content(
        &self,
        source_id: &str,
        book_url: &str,
        chapter_url: &str,
    ) -> DbResult<Option<ChapterContent>> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select title, content, raw_title, raw_content from book_content_cache
                     where source_id = ?1 and book_url = ?2 and chapter_url = ?3",
                    params![source_id, book_url, chapter_url],
                    |r| {
                        let title: Option<String> = r.get(0)?;
                        let content: String = r.get(1)?;
                        let raw_title: Option<String> = r.get(2)?;
                        let raw_content: Option<String> = r.get(3)?;
                        Ok(ChapterContent {
                            raw_title: raw_title.or_else(|| title.clone()),
                            raw_content: raw_content.or_else(|| Some(content.clone())),
                            title,
                            content,
                        })
                    },
                )
                .optional()?)
        })
    }

    pub fn cached_chapter_urls(&self, source_id: &str, book_url: &str) -> DbResult<HashSet<String>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select chapter_url from book_content_cache where source_id = ?1 and book_url = ?2",
            )?;
            let rows = stmt.query_map(params![source_id, book_url], |r| r.get::<_, String>(0))?;
            let mut out = HashSet::new();
            for r in rows {
                out.insert(r?);
            }
            Ok(out)
        })
    }

    pub fn get_cached_chapters_fallback(&self, source_id: &str, book_url: &str) -> DbResult<Vec<Chapter>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select chapter_url, title from book_content_cache
                 where source_id = ?1 and book_url = ?2
                 order by cached_at asc, chapter_url asc",
            )?;
            let rows = stmt.query_map(params![source_id, book_url], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?;
            let mut out = Vec::new();
            for (idx, r) in rows.enumerate() {
                let (url, title) = r?;
                out.push(Chapter {
                    index: idx as i32,
                    title: title.unwrap_or_else(|| format!("第{}章", idx + 1)),
                    url,
                });
            }
            Ok(out)
        })
    }

    pub fn cache_book_content(
        &self,
        source_id: &str,
        book_url: &str,
        chapter_url: &str,
        content: &ChapterContent,
    ) -> DbResult<()> {
        let now = now_ms();
        self.write(|db| {
            db.execute(
                "insert into book_content_cache(source_id, book_url, chapter_url, title, content, cached_at, raw_title, raw_content)
                 values(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 on conflict(source_id, book_url, chapter_url) do update set
                   title = excluded.title,
                   content = excluded.content,
                   cached_at = excluded.cached_at,
                   raw_title = coalesce(excluded.raw_title, book_content_cache.raw_title),
                   raw_content = coalesce(excluded.raw_content, book_content_cache.raw_content)",
                params![
                    source_id,
                    book_url,
                    chapter_url,
                    content.title,
                    content.content,
                    now,
                    content.raw_title,
                    content.raw_content
                ],
            )?;
            Ok(())
        })
    }

    pub fn delete_book_content_cache_entry(
        &self,
        source_id: &str,
        book_url: &str,
        chapter_url: &str,
    ) -> DbResult<usize> {
        if BookKind::is_local_ref(Some(source_id), Some(book_url)) {
            return Ok(0);
        }
        self.write(|db| {
            Ok(db.execute(
                "delete from book_content_cache where source_id = ?1 and book_url = ?2 and chapter_url = ?3",
                params![source_id, book_url, chapter_url],
            )?)
        })
    }

    pub fn clear_book_cache_content(&self, source_id: &str, book_url: &str) -> DbResult<usize> {
        if BookKind::is_local_ref(Some(source_id), Some(book_url)) {
            return Ok(0);
        }
        let now = now_ms();
        self.write(|db| {
            let tx = db.transaction()?;
            let n = tx.execute(
                "delete from book_content_cache where source_id = ?1 and book_url = ?2",
                params![source_id, book_url],
            )?;
            tx.execute(
                "update book_cache_status set cached_chapters = 0, state = 'idle', last_error = null, updated_at = ?1
                 where source_id = ?2 and book_url = ?3",
                params![now, source_id, book_url],
            )?;
            tx.commit()?;
            Ok(n)
        })
    }

    pub fn begin_book_cache(
        &self,
        source_id: &str,
        book_url: &str,
        total: i32,
        range_start: Option<i32>,
        range_end: Option<i32>,
    ) -> DbResult<()> {
        let now = now_ms();
        self.write(|db| {
            db.execute(
                "insert into book_cache_status(source_id, book_url, total_chapters, cached_chapters, state, last_error, updated_at, range_start, range_end)
                 values(?1, ?2, ?3, 0, 'caching', null, ?4, ?5, ?6)
                 on conflict(source_id, book_url) do update set
                   total_chapters = case when excluded.total_chapters > 0 then excluded.total_chapters else book_cache_status.total_chapters end,
                   state = 'caching',
                   last_error = null,
                   range_start = excluded.range_start,
                   range_end = excluded.range_end,
                   updated_at = excluded.updated_at",
                params![source_id, book_url, total, now, range_start, range_end],
            )?;
            Ok(())
        })
    }

    pub fn update_book_cache_progress(&self, source_id: &str, book_url: &str, cached_count: i32) -> DbResult<()> {
        let now = now_ms();
        self.write(|db| {
            db.execute(
                "update book_cache_status set cached_chapters = ?1, updated_at = ?2 where source_id = ?3 and book_url = ?4",
                params![cached_count, now, source_id, book_url],
            )?;
            Ok(())
        })
    }

    pub fn finish_book_cache(
        &self,
        source_id: &str,
        book_url: &str,
        total: Option<i32>,
        error: Option<&str>,
    ) -> DbResult<()> {
        let now = now_ms();
        let state = if error.is_some() { "failed" } else { "ready" };
        let trunc_err: Option<String> = error.map(|e| e.chars().take(500).collect());
        self.write(|db| {
            let toc_count: i32 = db.query_row(
                "select count(*) from book_chapter_index where source_id = ?1 and book_url = ?2",
                params![source_id, book_url],
                |r| r.get(0),
            )?;
            let count: i32 = if toc_count > 0 {
                db.query_row(
                    "select count(*) from book_content_cache cc
                     where cc.source_id = ?1 and cc.book_url = ?2
                       and exists (select 1 from book_chapter_index ci
                                   where ci.source_id = cc.source_id and ci.book_url = cc.book_url
                                     and ci.chapter_url = cc.chapter_url)",
                    params![source_id, book_url],
                    |r| r.get(0),
                )?
            } else {
                db.query_row(
                    "select count(*) from book_content_cache where source_id = ?1 and book_url = ?2",
                    params![source_id, book_url],
                    |r| r.get(0),
                )?
            };
            let insert_total = total.unwrap_or(count);
            db.execute(
                "insert into book_cache_status(source_id, book_url, total_chapters, cached_chapters, state, last_error, updated_at)
                 values(?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 on conflict(source_id, book_url) do update set
                   total_chapters = coalesce(?8, book_cache_status.total_chapters),
                   cached_chapters = ?4,
                   state = ?5,
                   last_error = ?6,
                   updated_at = ?7",
                params![source_id, book_url, insert_total, count, state, trunc_err, now, total],
            )?;
            Ok(())
        })
    }

    pub fn cache_requests(&self) -> DbResult<Vec<CachedBookRequest>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select s.source_id, s.book_url, s.toc_url, c.range_start, c.range_end
                 from book_shelf s
                 join book_cache_status c on c.source_id = s.source_id and c.book_url = s.book_url
                 where coalesce(s.book_kind, 'novel') = 'novel'
                   and c.state in ('pending', 'caching')
                   and s.source_id <> 'loc_book'
                   and s.book_url not like 'local://%'
                   and s.book_url not like 'content://%'
                 order by s.last_read_at desc",
            )?;
            let rows = stmt.query_map([], |r| {
                let range_start: Option<i32> = r.get(3)?;
                let range_end: Option<i32> = r.get(4)?;
                Ok(CachedBookRequest {
                    source_id: r.get(0)?,
                    book_url: r.get(1)?,
                    toc_url: r.get(2)?,
                    start_index: range_start,
                    end_index: range_end.and_then(|e| if e > 0 { Some(e - 1) } else { None }),
                    count: None,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn auto_cache_novel_candidates(&self, limit: usize) -> DbResult<Vec<CachedBookRequest>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select s.source_id, s.book_url, s.toc_url
                 from book_shelf s
                 left join book_cache_status c on c.source_id = s.source_id and c.book_url = s.book_url
                 where coalesce(s.book_kind, 'novel') = 'novel'
                   and coalesce(c.state, 'idle') <> 'ready'
                   and s.source_id <> 'loc_book'
                   and s.book_url not like 'local://%'
                   and s.book_url not like 'content://%'
                 order by s.last_read_at desc
                 limit ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], |r| {
                Ok(CachedBookRequest {
                    source_id: r.get(0)?,
                    book_url: r.get(1)?,
                    toc_url: r.get(2)?,
                    start_index: None,
                    end_index: None,
                    count: None,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn short_cached_chapter_contents(
        &self,
        source_id: &str,
        book_url: &str,
    ) -> DbResult<Vec<(String, String)>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select chapter_url, content from book_content_cache
                 where source_id = ?1 and book_url = ?2
                   and length(cast(content as blob)) < 600",
            )?;
            let rows = stmt.query_map(params![source_id, book_url], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn list_cached_contents_for_reclean(
        &self,
        source_id: &str,
        book_url: &str,
    ) -> DbResult<Vec<(String, Option<String>, String)>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select chapter_url, coalesce(raw_title, title), coalesce(raw_content, content)
                 from book_content_cache where source_id = ?1 and book_url = ?2",
            )?;
            let rows = stmt.query_map(params![source_id, book_url], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn update_recleaned_contents(
        &self,
        source_id: &str,
        book_url: &str,
        updates: &[(String, Option<String>, String, Option<String>, String)],
    ) -> DbResult<usize> {
        let now = now_ms();
        self.write(|db| {
            let tx = db.transaction()?;
            let mut count = 0usize;
            {
                let mut stmt = tx.prepare(
                    "update book_content_cache
                     set title = ?1, content = ?2, raw_title = ?3, raw_content = ?4, cached_at = ?5
                     where source_id = ?6 and book_url = ?7 and chapter_url = ?8",
                )?;
                for (ch_url, title, content, raw_t, raw_c) in updates {
                    count += stmt.execute(params![
                        title, content, raw_t, raw_c, now, source_id, book_url, ch_url
                    ])?;
                }
            }
            tx.commit()?;
            Ok(count)
        })
    }

    // ==================== Local Global Search ====================

    pub fn search_shelf(&self, query: &str, limit: i32) -> DbResult<SearchResponse> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(SearchResponse { items: vec![], total: 0, truncated: false });
        }
        let pat = format!("%{}%", q.to_lowercase());
        self.read(|db| {
            let fetch_limit = if limit > 0 { limit as i64 + 1 } else { i64::MAX / 2 };
            let mut stmt = db.prepare(
                "select source_id, book_url, name, author, cover_key
                 from book_shelf
                 where lower(name) like ?1 or lower(coalesce(author, '')) like ?1
                 order by last_read_at desc limit ?2",
            )?;
            let rows = stmt.query_map(params![pat, fetch_limit], |r| {
                Ok(SearchHit {
                    kind: "shelf".to_string(),
                    source_id: r.get(0)?,
                    book_url: r.get(1)?,
                    book_name: r.get(2)?,
                    book_author: r.get(3)?,
                    cover_key: r.get(4)?,
                    chapter_index: None,
                    chapter_title: None,
                    chapter_url: None,
                    snippet: None,
                })
            })?;
            let mut items = Vec::new();
            for r in rows {
                items.push(r?);
            }
            let truncated = limit > 0 && items.len() > limit as usize;
            if truncated {
                items.truncate(limit as usize);
            }
            let total = items.len() as i32;
            Ok(SearchResponse { items, total, truncated })
        })
    }

    pub fn search_toc(
        &self,
        query: &str,
        limit: i32,
        source_id: Option<&str>,
        book_url: Option<&str>,
    ) -> DbResult<SearchResponse> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(SearchResponse { items: vec![], total: 0, truncated: false });
        }
        let pat = format!("%{}%", q.to_lowercase());
        self.read(|db| {
            let fetch_limit = if limit > 0 { limit as i64 + 1 } else { i64::MAX / 2 };
            let mut items = Vec::new();
            if let (Some(sid), Some(burl)) = (source_id, book_url) {
                let mut stmt = db.prepare(
                    "select c.source_id, c.book_url, coalesce(s.name, ''), s.author, s.cover_key, c.chapter_index, c.title, c.chapter_url
                     from book_chapter_index c
                     left join book_shelf s on s.source_id = c.source_id and s.book_url = c.book_url
                     where c.source_id = ?1 and c.book_url = ?2 and lower(c.title) like ?3
                     order by c.chapter_index asc limit ?4",
                )?;
                let rows = stmt.query_map(params![sid, burl, pat, fetch_limit], row_to_toc_hit)?;
                for r in rows { items.push(r?); }
            } else {
                let mut stmt = db.prepare(
                    "select c.source_id, c.book_url, coalesce(s.name, ''), s.author, s.cover_key, c.chapter_index, c.title, c.chapter_url
                     from book_chapter_index c
                     left join book_shelf s on s.source_id = c.source_id and s.book_url = c.book_url
                     where lower(c.title) like ?1
                     order by coalesce(s.last_read_at, 0) desc, c.chapter_index asc limit ?2",
                )?;
                let rows = stmt.query_map(params![pat, fetch_limit], row_to_toc_hit)?;
                for r in rows { items.push(r?); }
            }
            let truncated = limit > 0 && items.len() > limit as usize;
            if truncated { items.truncate(limit as usize); }
            let total = items.len() as i32;
            Ok(SearchResponse { items, total, truncated })
        })
    }

    pub fn search_content(
        &self,
        query: &str,
        limit: i32,
        source_id: Option<&str>,
        book_url: Option<&str>,
    ) -> DbResult<SearchResponse> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(SearchResponse { items: vec![], total: 0, truncated: false });
        }
        let pat = format!("%{}%", q.to_lowercase());
        self.read(|db| {
            let fetch_limit = if limit > 0 { limit as i64 + 1 } else { i64::MAX / 2 };
            let mut items = Vec::new();
            let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<SearchHit> {
                let content: String = r.get(8)?;
                Ok(SearchHit {
                    kind: "content".to_string(),
                    source_id: r.get(0)?,
                    book_url: r.get(1)?,
                    book_name: r.get(2)?,
                    book_author: r.get(3)?,
                    cover_key: r.get(4)?,
                    chapter_index: r.get(5)?,
                    chapter_title: r.get(6)?,
                    chapter_url: r.get(7)?,
                    snippet: Some(build_search_snippet(&content, q)),
                })
            };
            if let (Some(sid), Some(burl)) = (source_id, book_url) {
                let mut stmt = db.prepare(
                    "select cc.source_id, cc.book_url, s.name, s.author, s.cover_key,
                            c.chapter_index, coalesce(c.title, cc.title), cc.chapter_url, cc.content
                     from book_content_cache cc
                     inner join book_shelf s on s.source_id = cc.source_id and s.book_url = cc.book_url
                     left join book_chapter_index c on c.source_id = cc.source_id and c.book_url = cc.book_url and c.chapter_url = cc.chapter_url
                     where cc.source_id = ?1 and cc.book_url = ?2 and lower(cc.content) like ?3
                     order by coalesce(c.chapter_index, 2147483647) asc, cc.chapter_url asc limit ?4",
                )?;
                let rows = stmt.query_map(params![sid, burl, pat, fetch_limit], map_row)?;
                for r in rows { items.push(r?); }
            } else {
                let mut stmt = db.prepare(
                    "select cc.source_id, cc.book_url, s.name, s.author, s.cover_key,
                            c.chapter_index, coalesce(c.title, cc.title), cc.chapter_url, cc.content
                     from book_content_cache cc
                     inner join book_shelf s on s.source_id = cc.source_id and s.book_url = cc.book_url
                     left join book_chapter_index c on c.source_id = cc.source_id and c.book_url = cc.book_url and c.chapter_url = cc.chapter_url
                     where lower(cc.content) like ?1
                     order by coalesce(s.last_read_at, 0) desc, coalesce(c.chapter_index, 2147483647) asc, cc.chapter_url asc limit ?2",
                )?;
                let rows = stmt.query_map(params![pat, fetch_limit], map_row)?;
                for r in rows { items.push(r?); }
            }
            let truncated = limit > 0 && items.len() > limit as usize;
            if truncated { items.truncate(limit as usize); }
            let total = items.len() as i32;
            Ok(SearchResponse { items, total, truncated })
        })
    }
}

fn row_to_toc_hit(r: &rusqlite::Row<'_>) -> rusqlite::Result<SearchHit> {
    Ok(SearchHit {
        kind: "toc".to_string(),
        source_id: r.get(0)?,
        book_url: r.get(1)?,
        book_name: r.get(2)?,
        book_author: r.get(3)?,
        cover_key: r.get(4)?,
        chapter_index: r.get(5)?,
        chapter_title: r.get(6)?,
        chapter_url: r.get(7)?,
        snippet: None,
    })
}

pub fn resolve_shelf_book_url(db: &Connection, source_id: &str, toc_url: &str) -> DbResult<Option<String>> {
    Ok(db
        .query_row(
            "select book_url from book_shelf where source_id = ?1 and (book_url = ?2 or toc_url = ?2) limit 1",
            params![source_id, toc_url],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn replace_chapter_index(
    db: &Connection,
    source_id: &str,
    book_url: &str,
    chapters: &[Chapter],
) -> DbResult<()> {
    db.execute(
        "delete from book_chapter_index where source_id = ?1 and book_url = ?2",
        params![source_id, book_url],
    )?;
    let mut stmt = db.prepare(
        "insert into book_chapter_index(source_id, book_url, chapter_url, chapter_index, title)
         values(?1, ?2, ?3, ?4, ?5)
         on conflict(source_id, book_url, chapter_url) do update set
           chapter_index = excluded.chapter_index,
           title = excluded.title",
    )?;
    for (idx, ch) in chapters.iter().enumerate() {
        stmt.execute(params![source_id, book_url, ch.url, idx as i32, ch.title])?;
    }
    Ok(())
}

pub fn backfill_chapter_index_conn(db: &mut Connection, limit: usize) -> DbResult<usize> {
    let candidates: Vec<(String, String, String)> = {
        let mut stmt = db.prepare(
            "select s.source_id, s.book_url, s.toc_url
             from book_shelf s
             where not exists (
               select 1 from book_chapter_index c where c.source_id = s.source_id and c.book_url = s.book_url
             )
             order by s.last_read_at desc limit ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    let mut done = 0usize;
    for (sid, burl, turl) in candidates {
        let raw: Option<String> = db
            .query_row(
                "select chapters_json from book_toc_cache where source_id = ?1 and toc_url in (?2, ?3) limit 1",
                params![sid, turl, burl],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(json) = raw {
            if let Ok(chapters) = serde_json::from_str::<Vec<Chapter>>(&json) {
                if !chapters.is_empty() {
                    let tx = db.transaction()?;
                    replace_chapter_index(&tx, &sid, &burl, &chapters)?;
                    tx.commit()?;
                    done += 1;
                }
            }
        }
    }
    Ok(done)
}

pub fn purge_orphan_text_caches_conn(db: &mut Connection) -> DbResult<OrphanCachePurgeResponse> {
    let mut alive: HashMap<String, Vec<String>> = HashMap::new();
    {
        let mut stmt = db.prepare("select source_id, book_url, toc_url from book_shelf")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })?;
        for r in rows {
            let (sid, burl, turl) = r?;
            let entry = alive.entry(sid).or_default();
            entry.push(burl);
            if !turl.is_empty() {
                entry.push(turl);
            }
        }
    }
    let is_alive = |sid: &str, url: &str| -> bool {
        let Some(urls) = alive.get(sid) else { return false; };
        let stripped = url.split(",{").next().unwrap_or(url).trim();
        for u in urls {
            if u == url || u == stripped {
                return true;
            }
            let u_stripped = u.split(",{").next().unwrap_or(u).trim();
            if u_stripped == stripped {
                return true;
            }
            if u_stripped.len() >= 8 && stripped.len() >= 8 && (stripped.contains(u_stripped) || u_stripped.contains(stripped)) {
                return true;
            }
        }
        false
    };

    let dead_content: Vec<(String, String)> = {
        let mut stmt = db.prepare("select distinct source_id, book_url from book_content_cache")?;
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(|r| r.ok())
            .filter(|(s, u)| !is_alive(s, u))
            .collect()
    };
    let dead_toc: Vec<(String, String)> = {
        let mut stmt = db.prepare("select distinct source_id, toc_url from book_toc_cache")?;
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(|r| r.ok())
            .filter(|(s, u)| !is_alive(s, u))
            .collect()
    };
    let dead_idx: Vec<(String, String)> = {
        let mut stmt = db.prepare("select distinct source_id, book_url from book_chapter_index")?;
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(|r| r.ok())
            .filter(|(s, u)| !is_alive(s, u))
            .collect()
    };

    let tx = db.transaction()?;
    let mut content_rows = 0i32;
    let mut toc_rows = 0i32;
    let mut chapter_index_rows = 0i32;
    for (s, u) in dead_content {
        content_rows += tx.execute(
            "delete from book_content_cache where source_id = ?1 and book_url = ?2",
            params![s, u],
        )? as i32;
    }
    for (s, u) in dead_toc {
        toc_rows += tx.execute(
            "delete from book_toc_cache where source_id = ?1 and toc_url = ?2",
            params![s, u],
        )? as i32;
    }
    for (s, u) in dead_idx {
        chapter_index_rows += tx.execute(
            "delete from book_chapter_index where source_id = ?1 and book_url = ?2",
            params![s, u],
        )? as i32;
    }
    tx.commit()?;
    Ok(OrphanCachePurgeResponse {
        content_rows,
        toc_rows,
        chapter_index_rows,
        total: content_rows + toc_rows + chapter_index_rows,
    })
}
