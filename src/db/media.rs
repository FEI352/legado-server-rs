use super::{now_ms, Database, DbResult};
use crate::models::{
    AudioCacheBookStat, AudioCacheRecord, BookCoverRow, CoverCacheRow, IllustrationRecord,
    MangaCacheBookStat, MangaChapterRecord, MangaImageRecord,
};
use rusqlite::{params, params_from_iter, OptionalExtension};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct CoverOwner {
    pub source_id: String,
    pub book_url: String,
    pub name: String,
}

impl Database {
    // ==================== Cover Cache & Book Cover Registry ====================

    pub fn record_cover_cache(
        &self,
        cover_key: &str,
        content_type: &str,
        file_path: Option<&str>,
    ) -> DbResult<()> {
        let ct = if content_type.trim().is_empty() { "image/*" } else { content_type };
        self.write(|db| {
            db.execute(
                "insert into cover_cache(cache_key, content_type, file_path) values(?1, ?2, ?3)
                 on conflict(cache_key) do update set
                   content_type = excluded.content_type,
                   file_path = coalesce(nullif(excluded.file_path, ''), cover_cache.file_path)",
                params![cover_key, ct, file_path.unwrap_or("")],
            )?;
            Ok(())
        })
    }

    pub fn cover_content_type(&self, key: &str) -> DbResult<Option<String>> {
        self.read(|db| {
            Ok(db
                .query_row("select content_type from cover_cache where cache_key = ?1", params![key], |r| r.get(0))
                .optional()?)
        })
    }

    pub fn cover_file_path(&self, key: &str) -> DbResult<Option<String>> {
        self.read(|db| {
            Ok(db
                .query_row("select file_path from cover_cache where cache_key = ?1", params![key], |r| r.get::<_, String>(0))
                .optional()?
                .filter(|s| !s.trim().is_empty()))
        })
    }

    pub fn update_cover_file_path(&self, key: &str, file_path: &str) -> DbResult<()> {
        self.write(|db| {
            db.execute(
                "update cover_cache set file_path = ?1 where cache_key = ?2",
                params![file_path, key],
            )?;
            Ok(())
        })
    }

    pub fn clear_cover_file_path(&self, key: &str) -> DbResult<()> {
        self.update_cover_file_path(key, "")
    }

    pub fn list_cover_cache(&self) -> DbResult<Vec<CoverCacheRow>> {
        self.read(|db| {
            let mut stmt = db.prepare("select cache_key, content_type, file_path from cover_cache")?;
            let rows = stmt.query_map([], |r| {
                Ok(CoverCacheRow {
                    cache_key: r.get(0)?,
                    content_type: r.get(1)?,
                    file_path: r.get(2)?,
                })
            })?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn cover_owners(&self, cover_key: &str) -> DbResult<Vec<CoverOwner>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select source_id, book_url, name from book_shelf where cover_key = ?1 order by last_read_at desc",
            )?;
            let rows = stmt.query_map(params![cover_key], |r| {
                Ok(CoverOwner {
                    source_id: r.get(0)?,
                    book_url: r.get(1)?,
                    name: r.get(2)?,
                })
            })?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn update_bookshelf_cover(
        &self,
        source_id: &str,
        book_url: &str,
        cover_key: &str,
        content_type: &str,
        cover_url: Option<&str>,
        file_path: Option<&str>,
    ) -> DbResult<bool> {
        self.write(|db| {
            let tx = db.transaction()?;
            tx.execute(
                "insert into cover_cache(cache_key, content_type, file_path) values(?1, ?2, ?3)
                 on conflict(cache_key) do update set
                   content_type = excluded.content_type,
                   file_path = coalesce(nullif(excluded.file_path, ''), cover_cache.file_path)",
                params![cover_key, content_type, file_path.unwrap_or("")],
            )?;
            let n = tx.execute(
                "update book_shelf set cover_key = ?1, cover_url = coalesce(?2, cover_url)
                 where source_id = ?3 and book_url = ?4",
                params![cover_key, cover_url, source_id, book_url],
            )?;
            tx.commit()?;
            Ok(n > 0)
        })
    }

    pub fn get_book_cover(&self, book_name: &str, book_author: Option<&str>) -> DbResult<Option<BookCoverRow>> {
        let author = book_author.map(str::trim).unwrap_or("");
        self.read(|db| {
            Ok(db
                .query_row(
                    "select book_name, book_author, cover_key, missing_attempts, last_attempt_at, updated_at
                     from book_cover where book_name = ?1 and book_author = ?2",
                    params![book_name.trim(), author],
                    |r| {
                        Ok(BookCoverRow {
                            book_name: r.get(0)?,
                            book_author: r.get(1)?,
                            cover_key: r.get(2)?,
                            missing_attempts: r.get(3)?,
                            last_attempt_at: r.get(4)?,
                            updated_at: r.get(5)?,
                        })
                    },
                )
                .optional()?)
        })
    }

    pub fn save_book_cover(&self, book_name: &str, book_author: Option<&str>, cover_key: &str) -> DbResult<()> {
        let author = book_author.map(str::trim).unwrap_or("");
        let now = now_ms();
        self.write(|db| {
            db.execute(
                "insert into book_cover(book_name, book_author, cover_key, missing_attempts, last_attempt_at, updated_at)
                 values(?1, ?2, ?3, 0, ?4, ?4)
                 on conflict(book_name, book_author) do update set
                   cover_key = excluded.cover_key,
                   missing_attempts = 0,
                   last_attempt_at = excluded.last_attempt_at,
                   updated_at = excluded.updated_at",
                params![book_name.trim(), author, cover_key, now],
            )?;
            Ok(())
        })
    }

    pub fn record_cover_miss(&self, book_name: &str, book_author: Option<&str>) -> DbResult<i32> {
        let author = book_author.map(str::trim).unwrap_or("");
        let now = now_ms();
        self.write(|db| {
            db.execute(
                "insert into book_cover(book_name, book_author, cover_key, missing_attempts, last_attempt_at, updated_at)
                 values(?1, ?2, null, 1, ?3, ?3)
                 on conflict(book_name, book_author) do update set
                   missing_attempts = case when book_cover.cover_key is null then book_cover.missing_attempts + 1 else book_cover.missing_attempts end,
                   last_attempt_at = excluded.last_attempt_at,
                   updated_at = excluded.updated_at",
                params![book_name.trim(), author, now],
            )?;
            let attempts: i32 = db.query_row(
                "select missing_attempts from book_cover where book_name = ?1 and book_author = ?2",
                params![book_name.trim(), author],
                |r| r.get(0),
            )?;
            Ok(attempts)
        })
    }

    pub fn clear_book_cover(&self, book_name: &str, book_author: Option<&str>) -> DbResult<Option<String>> {
        let author = book_author.map(str::trim).unwrap_or("");
        self.write(|db| {
            let old: Option<String> = db
                .query_row(
                    "select cover_key from book_cover where book_name = ?1 and book_author = ?2",
                    params![book_name.trim(), author],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            db.execute(
                "delete from book_cover where book_name = ?1 and book_author = ?2",
                params![book_name.trim(), author],
            )?;
            Ok(old)
        })
    }

    pub fn is_cover_key_referenced(&self, cover_key: &str) -> DbResult<bool> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select 1 from book_shelf where cover_key = ?1 union select 1 from book_cover where cover_key = ?1 limit 1",
                    params![cover_key],
                    |_| Ok(()),
                )
                .optional()?
                .is_some())
        })
    }

    pub fn delete_cover_cache_row(&self, cover_key: &str) -> DbResult<bool> {
        self.write(|db| Ok(db.execute("delete from cover_cache where cache_key = ?1", params![cover_key])? > 0))
    }

    pub fn attach_cover_to_shelf_rows(&self, book_name: &str, book_author: Option<&str>, cover_key: &str) -> DbResult<usize> {
        let author = book_author.map(str::trim).unwrap_or("");
        self.write(|db| {
            Ok(db.execute(
                "update book_shelf set cover_key = ?1 where name = ?2 and coalesce(author, '') = ?3",
                params![cover_key, book_name.trim(), author],
            )?)
        })
    }

    pub fn clear_cover_on_shelf_rows(&self, book_name: &str, book_author: Option<&str>) -> DbResult<Vec<String>> {
        let author = book_author.map(str::trim).unwrap_or("");
        self.write(|db| {
            let mut stmt = db.prepare(
                "select distinct cover_key from book_shelf where name = ?1 and coalesce(author, '') = ?2 and cover_key is not null and cover_key <> ''",
            )?;
            let old_keys: Vec<String> = stmt
                .query_map(params![book_name.trim(), author], |r| r.get(0))?
                .filter_map(|r| r.ok())
                .collect();
            db.execute(
                "update book_shelf set cover_key = null where name = ?1 and coalesce(author, '') = ?2",
                params![book_name.trim(), author],
            )?;
            Ok(old_keys)
        })
    }

    // ==================== Manga Chapter & Image Cache ====================

    pub fn get_manga_chapter(&self, source_id: &str, book_url: &str, chapter_url: &str) -> DbResult<Option<MangaChapterRecord>> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select source_id,book_url,chapter_url,chapter_index,pinned,images_json,total,ready,skipped,state,last_error,created_at,updated_at
                     from manga_chapter_cache where source_id = ?1 and book_url = ?2 and chapter_url = ?3",
                    params![source_id, book_url, chapter_url],
                    row_to_manga_chapter,
                )
                .optional()?)
        })
    }

    pub fn save_manga_chapter(&self, rec: &MangaChapterRecord) -> DbResult<()> {
        let now = now_ms();
        let created = if rec.created_at > 0 { rec.created_at } else { now };
        self.write(|db| {
            db.execute(
                "insert into manga_chapter_cache(source_id,book_url,chapter_url,chapter_index,pinned,images_json,total,ready,skipped,state,last_error,created_at,updated_at)
                 values(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
                 on conflict(source_id, book_url, chapter_url) do update set
                   chapter_index = excluded.chapter_index,
                   pinned = max(manga_chapter_cache.pinned, excluded.pinned),
                   images_json = excluded.images_json,
                   total = excluded.total,
                   ready = excluded.ready,
                   skipped = excluded.skipped,
                   state = excluded.state,
                   last_error = excluded.last_error,
                   updated_at = excluded.updated_at",
                params![
                    rec.source_id,
                    rec.book_url,
                    rec.chapter_url,
                    rec.chapter_index,
                    if rec.pinned { 1 } else { 0 },
                    rec.images_json,
                    rec.total,
                    rec.ready,
                    rec.skipped,
                    rec.state,
                    rec.last_error,
                    created,
                    now
                ],
            )?;
            Ok(())
        })
    }

    pub fn update_manga_chapter_progress(
        &self,
        source_id: &str,
        book_url: &str,
        chapter_url: &str,
        ready: i32,
        total: i32,
        state: &str,
        last_error: Option<&str>,
    ) -> DbResult<()> {
        let now = now_ms();
        self.write(|db| {
            db.execute(
                "update manga_chapter_cache set ready = ?1, total = ?2, state = ?3, last_error = ?4, updated_at = ?5
                 where source_id = ?6 and book_url = ?7 and chapter_url = ?8",
                params![ready, total, state, last_error, now, source_id, book_url, chapter_url],
            )?;
            Ok(())
        })
    }

    pub fn list_ready_manga_chapter_urls(&self, source_id: &str, book_url: &str) -> DbResult<Vec<String>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select chapter_url from manga_chapter_cache where source_id = ?1 and book_url = ?2 and state = 'ready'",
            )?;
            let rows = stmt.query_map(params![source_id, book_url], |r| r.get(0))?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn ready_manga_chapter_counts_by_book(&self) -> DbResult<HashMap<(String, String), i32>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select source_id, book_url, count(*) from manga_chapter_cache where state = 'ready' group by source_id, book_url",
            )?;
            let mut map = HashMap::new();
            for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i32>(2)?)))? {
                let (s, u, c) = r?;
                map.insert((s, u), c);
            }
            Ok(map)
        })
    }

    pub fn set_manga_book_pinned(&self, source_id: &str, book_url: &str, pinned: bool) -> DbResult<()> {
        let now = now_ms();
        self.write(|db| {
            db.execute(
                "update manga_chapter_cache set pinned = ?1, updated_at = ?2 where source_id = ?3 and book_url = ?4",
                params![if pinned { 1 } else { 0 }, now, source_id, book_url],
            )?;
            Ok(())
        })
    }

    pub fn delete_manga_chapters(&self, source_id: &str, book_url: &str) -> DbResult<usize> {
        self.write(|db| {
            Ok(db.execute(
                "delete from manga_chapter_cache where source_id = ?1 and book_url = ?2",
                params![source_id, book_url],
            )?)
        })
    }

    pub fn find_manga_image_by_url_hash(&self, url_hash: &str) -> DbResult<Option<MangaImageRecord>> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select url_hash,cache_key,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,content_type,byte_size,width,height,state,last_error,created_at,last_access_at,file_path
                     from manga_image_cache where url_hash = ?1",
                    params![url_hash],
                    row_to_manga_image,
                )
                .optional()?)
        })
    }

    pub fn register_manga_images(&self, records: &[MangaImageRecord]) -> DbResult<()> {
        if records.is_empty() { return Ok(()); }
        let now = now_ms();
        self.write(|db| {
            let tx = db.transaction()?;
            {
                let mut stmt = tx.prepare(
                    "insert into manga_image_cache(url_hash,cache_key,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,content_type,byte_size,width,height,state,last_error,created_at,last_access_at,file_path)
                     values(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)
                     on conflict(url_hash) do update set
                       chapter_index = excluded.chapter_index,
                       segment_index = excluded.segment_index,
                       upstream_url = excluded.upstream_url,
                       last_access_at = excluded.last_access_at",
                )?;
                for rec in records {
                    stmt.execute(params![
                        rec.url_hash,
                        rec.cache_key,
                        rec.source_id,
                        rec.book_url,
                        rec.chapter_url,
                        rec.chapter_index,
                        rec.segment_index,
                        rec.upstream_url,
                        rec.content_type,
                        rec.byte_size,
                        rec.width,
                        rec.height,
                        rec.state,
                        rec.last_error,
                        if rec.created_at > 0 { rec.created_at } else { now },
                        if rec.last_access_at > 0 { rec.last_access_at } else { now },
                        rec.file_path
                    ])?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn record_manga_image(&self, rec: &MangaImageRecord) -> DbResult<()> {
        let now = now_ms();
        self.write(|db| {
            db.execute(
                "insert into manga_image_cache(url_hash,cache_key,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,content_type,byte_size,width,height,state,last_error,created_at,last_access_at,file_path)
                 values(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,'ready',null,?13,?14,?15)
                 on conflict(url_hash) do update set
                   cache_key = excluded.cache_key,
                   content_type = excluded.content_type,
                   byte_size = excluded.byte_size,
                   width = coalesce(excluded.width, manga_image_cache.width),
                   height = coalesce(excluded.height, manga_image_cache.height),
                   state = 'ready',
                   last_error = null,
                   last_access_at = excluded.last_access_at,
                   file_path = coalesce(nullif(excluded.file_path, ''), manga_image_cache.file_path)",
                params![
                    rec.url_hash,
                    rec.cache_key,
                    rec.source_id,
                    rec.book_url,
                    rec.chapter_url,
                    rec.chapter_index,
                    rec.segment_index,
                    rec.upstream_url,
                    rec.content_type,
                    rec.byte_size,
                    rec.width,
                    rec.height,
                    if rec.created_at > 0 { rec.created_at } else { now },
                    now,
                    rec.file_path
                ],
            )?;
            Ok(())
        })
    }

    pub fn list_manga_images_for_chapter(&self, source_id: &str, book_url: &str, chapter_url: &str) -> DbResult<Vec<MangaImageRecord>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select url_hash,cache_key,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,content_type,byte_size,width,height,state,last_error,created_at,last_access_at,file_path
                 from manga_image_cache where source_id = ?1 and book_url = ?2 and chapter_url = ?3
                 order by segment_index asc",
            )?;
            let rows = stmt.query_map(params![source_id, book_url, chapter_url], row_to_manga_image)?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn mark_manga_image_failed(&self, url_hash: &str, error: &str) -> DbResult<()> {
        let err: String = error.chars().take(500).collect();
        self.write(|db| {
            db.execute(
                "update manga_image_cache set state = 'failed', last_error = ?1 where url_hash = ?2",
                params![err, url_hash],
            )?;
            Ok(())
        })
    }

    pub fn touch_manga_image(&self, url_hash: &str) -> DbResult<()> {
        let now = now_ms();
        self.write(|db| {
            db.execute("update manga_image_cache set last_access_at = ?1 where url_hash = ?2", params![now, url_hash])?;
            Ok(())
        })
    }

    pub fn update_manga_image_file_path(&self, url_hash: &str, file_path: &str) -> DbResult<()> {
        self.write(|db| {
            db.execute("update manga_image_cache set file_path = ?1 where url_hash = ?2", params![file_path, url_hash])?;
            Ok(())
        })
    }

    pub fn sum_manga_image_bytes(&self) -> DbResult<i64> {
        self.read(|db| Ok(db.query_row("select coalesce(sum(byte_size), 0) from manga_image_cache where state = 'ready'", [], |r| r.get(0))?))
    }

    pub fn count_manga_images(&self) -> DbResult<i32> {
        self.read(|db| Ok(db.query_row("select count(*) from manga_image_cache where state = 'ready'", [], |r| r.get(0))?))
    }

    pub fn list_manga_images_by_last_access(&self, limit: usize) -> DbResult<Vec<MangaImageRecord>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select url_hash,cache_key,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,content_type,byte_size,width,height,state,last_error,created_at,last_access_at,file_path
                 from manga_image_cache where state = 'ready' order by last_access_at asc limit ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], row_to_manga_image)?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn list_pinned_manga_books(&self) -> DbResult<HashSet<(String, String)>> {
        self.read(|db| {
            let mut stmt = db.prepare("select distinct source_id, book_url from manga_chapter_cache where pinned = 1")?;
            let mut set = HashSet::new();
            for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                set.insert(r?);
            }
            Ok(set)
        })
    }

    pub fn list_manga_images_by_book(&self, source_id: &str, book_url: &str) -> DbResult<Vec<MangaImageRecord>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select url_hash,cache_key,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,content_type,byte_size,width,height,state,last_error,created_at,last_access_at,file_path
                 from manga_image_cache where source_id = ?1 and book_url = ?2",
            )?;
            let rows = stmt.query_map(params![source_id, book_url], row_to_manga_image)?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn delete_manga_image_rows(&self, url_hashes: &[String]) -> DbResult<usize> {
        if url_hashes.is_empty() { return Ok(0); }
        self.write(|db| {
            let tx = db.transaction()?;
            let mut n = 0usize;
            for chunk in url_hashes.chunks(200) {
                let ph: Vec<String> = (1..=chunk.len()).map(|i| format!("?{i}")).collect();
                let sql = format!("delete from manga_image_cache where url_hash in ({})", ph.join(","));
                n += tx.execute(&sql, params_from_iter(chunk.iter()))?;
            }
            tx.commit()?;
            Ok(n)
        })
    }

    pub fn delete_manga_image_rows_by_book(&self, source_id: &str, book_url: &str) -> DbResult<usize> {
        self.write(|db| {
            Ok(db.execute(
                "delete from manga_image_cache where source_id = ?1 and book_url = ?2",
                params![source_id, book_url],
            )?)
        })
    }

    pub fn delete_all_manga_image_rows(&self) -> DbResult<usize> {
        self.write(|db| Ok(db.execute("delete from manga_image_cache", [])?))
    }

    pub fn manga_cache_stats_by_book(&self) -> DbResult<Vec<MangaCacheBookStat>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select m.source_id, m.book_url,
                        (select s.name from book_shelf s where s.source_id = m.source_id and s.book_url = m.book_url limit 1) as bname,
                        count(*) as img_cnt,
                        coalesce(sum(m.byte_size), 0) as total_bytes,
                        (select count(*) from manga_chapter_cache mc where mc.source_id = m.source_id and mc.book_url = m.book_url) as ch_cnt,
                        (select count(*) from manga_chapter_cache mc where mc.source_id = m.source_id and mc.book_url = m.book_url and mc.state = 'ready') as ready_cnt,
                        exists(select 1 from manga_chapter_cache mc where mc.source_id = m.source_id and mc.book_url = m.book_url and mc.pinned = 1) as is_pinned
                 from manga_image_cache m
                 where m.state = 'ready'
                 group by m.source_id, m.book_url
                 order by total_bytes desc",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(MangaCacheBookStat {
                    source_id: r.get(0)?,
                    book_url: r.get(1)?,
                    name: r.get(2)?,
                    image_count: r.get(3)?,
                    total_bytes: r.get(4)?,
                    chapter_count: r.get(5)?,
                    ready_chapter_count: r.get(6)?,
                    pinned: r.get::<_, i64>(7)? != 0,
                })
            })?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    // ==================== Audio Cache ====================

    pub fn find_audio_by_key(&self, cache_key: &str) -> DbResult<Option<AudioCacheRecord>> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select cache_key,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,headers_json,content_type,byte_size,duration_ms,state,last_error,pinned,listened,created_at,last_access_at,file_path
                     from audio_cache where cache_key = ?1",
                    params![cache_key],
                    row_to_audio,
                )
                .optional()?)
        })
    }

    pub fn register_audio_tracks(&self, records: &[AudioCacheRecord], keep_keys: &[String]) -> DbResult<()> {
        if records.is_empty() { return Ok(()); }
        let now = now_ms();
        let first = &records[0];
        self.write(|db| {
            let tx = db.transaction()?;
            if !keep_keys.is_empty() {
                let ph: Vec<String> = (4..=keep_keys.len() + 3).map(|i| format!("?{i}")).collect();
                let sql = format!(
                    "delete from audio_cache where source_id = ?1 and book_url = ?2 and chapter_url = ?3 and cache_key not in ({})",
                    ph.join(",")
                );
                let mut p: Vec<rusqlite::types::Value> = Vec::with_capacity(keep_keys.len() + 3);
                p.push(rusqlite::types::Value::Text(first.source_id.clone()));
                p.push(rusqlite::types::Value::Text(first.book_url.clone()));
                p.push(rusqlite::types::Value::Text(first.chapter_url.clone()));
                for k in keep_keys {
                    p.push(rusqlite::types::Value::Text(k.clone()));
                }
                tx.execute(&sql, params_from_iter(p.iter()))?;
            }
            {
                let mut stmt = tx.prepare(
                    "insert into audio_cache(cache_key,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,headers_json,content_type,byte_size,duration_ms,state,last_error,pinned,listened,created_at,last_access_at,file_path)
                     values(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)
                     on conflict(cache_key) do update set
                       chapter_index = excluded.chapter_index,
                       segment_index = excluded.segment_index,
                       upstream_url = excluded.upstream_url,
                       headers_json = coalesce(excluded.headers_json, audio_cache.headers_json),
                       last_access_at = excluded.last_access_at",
                )?;
                for rec in records {
                    stmt.execute(params![
                        rec.cache_key,
                        rec.source_id,
                        rec.book_url,
                        rec.chapter_url,
                        rec.chapter_index,
                        rec.segment_index,
                        rec.upstream_url,
                        rec.headers_json,
                        rec.content_type,
                        rec.byte_size,
                        rec.duration_ms,
                        rec.state,
                        rec.last_error,
                        if rec.pinned { 1 } else { 0 },
                        if rec.listened { 1 } else { 0 },
                        if rec.created_at > 0 { rec.created_at } else { now },
                        if rec.last_access_at > 0 { rec.last_access_at } else { now },
                        rec.file_path
                    ])?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn list_audio_for_chapter(&self, source_id: &str, book_url: &str, chapter_url: &str) -> DbResult<Vec<AudioCacheRecord>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select cache_key,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,headers_json,content_type,byte_size,duration_ms,state,last_error,pinned,listened,created_at,last_access_at,file_path
                 from audio_cache where source_id = ?1 and book_url = ?2 and chapter_url = ?3
                 order by segment_index asc",
            )?;
            let rows = stmt.query_map(params![source_id, book_url, chapter_url], row_to_audio)?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn record_audio_track(&self, rec: &AudioCacheRecord) -> DbResult<()> {
        let now = now_ms();
        self.write(|db| {
            db.execute(
                "insert into audio_cache(cache_key,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,headers_json,content_type,byte_size,duration_ms,state,last_error,pinned,listened,created_at,last_access_at,file_path)
                 values(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'ready',null,?12,?13,?14,?15,?16)
                 on conflict(cache_key) do update set
                   content_type = excluded.content_type,
                   byte_size = excluded.byte_size,
                   state = 'ready',
                   last_error = null,
                   last_access_at = excluded.last_access_at,
                   file_path = coalesce(nullif(excluded.file_path, ''), audio_cache.file_path)",
                params![
                    rec.cache_key,
                    rec.source_id,
                    rec.book_url,
                    rec.chapter_url,
                    rec.chapter_index,
                    rec.segment_index,
                    rec.upstream_url,
                    rec.headers_json,
                    rec.content_type,
                    rec.byte_size,
                    rec.duration_ms,
                    if rec.pinned { 1 } else { 0 },
                    if rec.listened { 1 } else { 0 },
                    if rec.created_at > 0 { rec.created_at } else { now },
                    now,
                    rec.file_path
                ],
            )?;
            Ok(())
        })
    }

    pub fn mark_audio_failed(&self, cache_key: &str, error: &str) -> DbResult<()> {
        let err: String = error.chars().take(500).collect();
        self.write(|db| {
            db.execute("update audio_cache set state = 'failed', last_error = ?1 where cache_key = ?2", params![err, cache_key])?;
            Ok(())
        })
    }

    pub fn touch_audio(&self, cache_key: &str) -> DbResult<()> {
        let now = now_ms();
        self.write(|db| {
            db.execute("update audio_cache set last_access_at = ?1 where cache_key = ?2", params![now, cache_key])?;
            Ok(())
        })
    }

    pub fn update_audio_duration(&self, cache_key: &str, duration_ms: i64) -> DbResult<()> {
        if duration_ms <= 0 { return Ok(()); }
        self.write(|db| {
            db.execute("update audio_cache set duration_ms = ?1 where cache_key = ?2", params![duration_ms, cache_key])?;
            Ok(())
        })
    }

    pub fn mark_audio_listened(&self, cache_key: &str) -> DbResult<()> {
        self.write(|db| {
            db.execute("update audio_cache set listened = 1 where cache_key = ?1", params![cache_key])?;
            Ok(())
        })
    }

    pub fn sum_audio_bytes(&self) -> DbResult<i64> {
        self.read(|db| Ok(db.query_row("select coalesce(sum(byte_size), 0) from audio_cache where state = 'ready'", [], |r| r.get(0))?))
    }

    pub fn count_audio_tracks(&self) -> DbResult<i32> {
        self.read(|db| Ok(db.query_row("select count(*) from audio_cache where state = 'ready'", [], |r| r.get(0))?))
    }

    pub fn list_audio_by_last_access(&self, limit: usize) -> DbResult<Vec<AudioCacheRecord>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select cache_key,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,headers_json,content_type,byte_size,duration_ms,state,last_error,pinned,listened,created_at,last_access_at,file_path
                 from audio_cache where state = 'ready' order by last_access_at asc limit ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], row_to_audio)?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn list_pinned_audio_books(&self) -> DbResult<HashSet<(String, String)>> {
        self.read(|db| {
            let mut stmt = db.prepare("select distinct source_id, book_url from audio_cache where pinned = 1")?;
            let mut set = HashSet::new();
            for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                set.insert(r?);
            }
            Ok(set)
        })
    }

    pub fn set_audio_book_pinned(&self, source_id: &str, book_url: &str, pinned: bool) -> DbResult<()> {
        self.write(|db| {
            db.execute(
                "update audio_cache set pinned = ?1 where source_id = ?2 and book_url = ?3",
                params![if pinned { 1 } else { 0 }, source_id, book_url],
            )?;
            Ok(())
        })
    }

    pub fn list_audio_by_book(&self, source_id: &str, book_url: &str) -> DbResult<Vec<AudioCacheRecord>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select cache_key,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,headers_json,content_type,byte_size,duration_ms,state,last_error,pinned,listened,created_at,last_access_at,file_path
                 from audio_cache where source_id = ?1 and book_url = ?2",
            )?;
            let rows = stmt.query_map(params![source_id, book_url], row_to_audio)?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn delete_audio_rows(&self, keys: &[String]) -> DbResult<usize> {
        if keys.is_empty() { return Ok(0); }
        self.write(|db| {
            let tx = db.transaction()?;
            let mut n = 0usize;
            for chunk in keys.chunks(200) {
                let ph: Vec<String> = (1..=chunk.len()).map(|i| format!("?{i}")).collect();
                let sql = format!("delete from audio_cache where cache_key in ({})", ph.join(","));
                n += tx.execute(&sql, params_from_iter(chunk.iter()))?;
            }
            tx.commit()?;
            Ok(n)
        })
    }

    pub fn delete_audio_rows_by_book(&self, source_id: &str, book_url: &str) -> DbResult<usize> {
        self.write(|db| {
            Ok(db.execute(
                "delete from audio_cache where source_id = ?1 and book_url = ?2",
                params![source_id, book_url],
            )?)
        })
    }

    pub fn delete_all_audio_rows(&self) -> DbResult<usize> {
        self.write(|db| Ok(db.execute("delete from audio_cache", [])?))
    }

    pub fn update_audio_file_path(&self, cache_key: &str, file_path: &str) -> DbResult<()> {
        self.write(|db| {
            db.execute("update audio_cache set file_path = ?1 where cache_key = ?2", params![file_path, cache_key])?;
            Ok(())
        })
    }

    pub fn ready_audio_chapters(&self, source_id: &str, book_url: &str) -> DbResult<Vec<String>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select chapter_url from audio_cache
                 where source_id = ?1 and book_url = ?2
                 group by chapter_url
                 having count(*) > 0 and sum(case when state = 'ready' then 1 else 0 end) = count(*)",
            )?;
            let rows = stmt.query_map(params![source_id, book_url], |r| r.get(0))?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn ready_audio_chapter_counts_by_book(&self) -> DbResult<HashMap<(String, String), i32>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select source_id, book_url, count(*) from (
                   select source_id, book_url, chapter_url from audio_cache
                   group by source_id, book_url, chapter_url
                   having count(*) > 0 and sum(case when state = 'ready' then 1 else 0 end) = count(*)
                 ) group by source_id, book_url",
            )?;
            let mut map = HashMap::new();
            for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i32>(2)?)))? {
                let (s, u, c) = r?;
                map.insert((s, u), c);
            }
            Ok(map)
        })
    }

    pub fn audio_cache_stats_by_book(&self) -> DbResult<Vec<AudioCacheBookStat>> {
        let ready_map = self.ready_audio_chapter_counts_by_book()?;
        self.read(|db| {
            let mut stmt = db.prepare(
                "select a.source_id, a.book_url,
                        (select s.name from book_shelf s where s.source_id = a.source_id and s.book_url = a.book_url limit 1) as bname,
                        count(*) as track_cnt,
                        coalesce(sum(a.byte_size), 0) as total_bytes,
                        count(distinct a.chapter_url) as ch_cnt,
                        max(a.pinned) as is_pinned
                 from audio_cache a
                 where a.state = 'ready'
                 group by a.source_id, a.book_url
                 order by total_bytes desc",
            )?;
            let rows = stmt.query_map([], |r| {
                let sid: String = r.get(0)?;
                let burl: String = r.get(1)?;
                let ready = ready_map.get(&(sid.clone(), burl.clone())).copied().unwrap_or(0);
                Ok(AudioCacheBookStat {
                    source_id: sid,
                    book_url: burl,
                    name: r.get(2)?,
                    track_count: r.get(3)?,
                    total_bytes: r.get(4)?,
                    chapter_count: r.get(5)?,
                    ready_chapter_count: ready,
                    pinned: r.get::<_, i64>(6)? != 0,
                })
            })?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    // ==================== Novel Illustration Cache ====================

    pub fn find_illustration_by_url_hash(&self, url_hash: &str) -> DbResult<Option<IllustrationRecord>> {
        self.read(|db| {
            Ok(db
                .query_row(
                    "select url_hash,source_id,book_url,chapter_url,upstream_url,chapter_index,segment_index,content_type,byte_size,cache_key,state,created_at,last_access_at,file_path
                     from illustration_cache where url_hash = ?1",
                    params![url_hash],
                    row_to_illustration,
                )
                .optional()?)
        })
    }

    pub fn insert_illustration_rows(&self, records: &[IllustrationRecord]) -> DbResult<()> {
        if records.is_empty() { return Ok(()); }
        let now = now_ms();
        self.write(|db| {
            let tx = db.transaction()?;
            {
                let mut stmt = tx.prepare(
                    "insert into illustration_cache(url_hash,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,content_type,byte_size,cache_key,state,created_at,last_access_at,file_path)
                     values(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
                     on conflict(url_hash) do nothing",
                )?;
                for rec in records {
                    stmt.execute(params![
                        rec.url_hash,
                        rec.source_id,
                        rec.book_url,
                        rec.chapter_url,
                        rec.chapter_index,
                        rec.segment_index,
                        rec.upstream_url,
                        rec.content_type,
                        rec.byte_size,
                        rec.cache_key,
                        rec.state,
                        if rec.created_at > 0 { rec.created_at } else { now },
                        if rec.last_access_at > 0 { rec.last_access_at } else { now },
                        rec.file_path
                    ])?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn record_illustration(&self, rec: &IllustrationRecord) -> DbResult<()> {
        let now = now_ms();
        self.write(|db| {
            db.execute(
                "insert into illustration_cache(url_hash,source_id,book_url,chapter_url,chapter_index,segment_index,upstream_url,content_type,byte_size,cache_key,state,created_at,last_access_at,file_path)
                 values(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'ready',?11,?12,?13)
                 on conflict(url_hash) do update set
                   content_type = excluded.content_type,
                   byte_size = excluded.byte_size,
                   cache_key = excluded.cache_key,
                   state = 'ready',
                   last_access_at = excluded.last_access_at,
                   file_path = coalesce(nullif(excluded.file_path, ''), illustration_cache.file_path)",
                params![
                    rec.url_hash,
                    rec.source_id,
                    rec.book_url,
                    rec.chapter_url,
                    rec.chapter_index,
                    rec.segment_index,
                    rec.upstream_url,
                    rec.content_type,
                    rec.byte_size,
                    rec.cache_key,
                    if rec.created_at > 0 { rec.created_at } else { now },
                    now,
                    rec.file_path
                ],
            )?;
            Ok(())
        })
    }

    pub fn list_illustrations_by_book(&self, source_id: &str, book_url: &str) -> DbResult<Vec<IllustrationRecord>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "select url_hash,source_id,book_url,chapter_url,upstream_url,chapter_index,segment_index,content_type,byte_size,cache_key,state,created_at,last_access_at,file_path
                 from illustration_cache where source_id = ?1 and book_url = ?2",
            )?;
            let rows = stmt.query_map(params![source_id, book_url], row_to_illustration)?;
            let mut out = Vec::new();
            for r in rows { out.push(r?); }
            Ok(out)
        })
    }

    pub fn delete_illustration_rows_by_book(&self, source_id: &str, book_url: &str) -> DbResult<usize> {
        self.write(|db| {
            Ok(db.execute(
                "delete from illustration_cache where source_id = ?1 and book_url = ?2",
                params![source_id, book_url],
            )?)
        })
    }

    pub fn update_illustration_file_path(&self, url_hash: &str, file_path: &str) -> DbResult<()> {
        self.write(|db| {
            db.execute("update illustration_cache set file_path = ?1 where url_hash = ?2", params![file_path, url_hash])?;
            Ok(())
        })
    }
}

fn row_to_manga_chapter(r: &rusqlite::Row<'_>) -> rusqlite::Result<MangaChapterRecord> {
    Ok(MangaChapterRecord {
        source_id: r.get(0)?,
        book_url: r.get(1)?,
        chapter_url: r.get(2)?,
        chapter_index: r.get(3)?,
        pinned: r.get::<_, i64>(4)? != 0,
        images_json: r.get(5)?,
        total: r.get(6)?,
        ready: r.get(7)?,
        skipped: r.get(8)?,
        state: r.get(9)?,
        last_error: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

fn row_to_manga_image(r: &rusqlite::Row<'_>) -> rusqlite::Result<MangaImageRecord> {
    Ok(MangaImageRecord {
        url_hash: r.get(0)?,
        cache_key: r.get(1)?,
        source_id: r.get(2)?,
        book_url: r.get(3)?,
        chapter_url: r.get(4)?,
        chapter_index: r.get(5)?,
        segment_index: r.get(6)?,
        upstream_url: r.get(7)?,
        content_type: r.get(8)?,
        byte_size: r.get(9)?,
        width: r.get(10)?,
        height: r.get(11)?,
        state: r.get(12)?,
        last_error: r.get(13)?,
        created_at: r.get(14)?,
        last_access_at: r.get(15)?,
        file_path: r.get(16)?,
    })
}

fn row_to_audio(r: &rusqlite::Row<'_>) -> rusqlite::Result<AudioCacheRecord> {
    Ok(AudioCacheRecord {
        cache_key: r.get(0)?,
        source_id: r.get(1)?,
        book_url: r.get(2)?,
        chapter_url: r.get(3)?,
        chapter_index: r.get(4)?,
        segment_index: r.get(5)?,
        upstream_url: r.get(6)?,
        headers_json: r.get(7)?,
        content_type: r.get(8)?,
        byte_size: r.get(9)?,
        duration_ms: r.get(10)?,
        state: r.get(11)?,
        last_error: r.get(12)?,
        pinned: r.get::<_, i64>(13)? != 0,
        listened: r.get::<_, i64>(14)? != 0,
        created_at: r.get(15)?,
        last_access_at: r.get(16)?,
        file_path: r.get(17)?,
    })
}

fn row_to_illustration(r: &rusqlite::Row<'_>) -> rusqlite::Result<IllustrationRecord> {
    Ok(IllustrationRecord {
        url_hash: r.get(0)?,
        source_id: r.get(1)?,
        book_url: r.get(2)?,
        chapter_url: r.get(3)?,
        upstream_url: r.get(4)?,
        chapter_index: r.get(5)?,
        segment_index: r.get(6)?,
        content_type: r.get(7)?,
        byte_size: r.get(8)?,
        cache_key: r.get(9)?,
        state: r.get(10)?,
        created_at: r.get(11)?,
        last_access_at: r.get(12)?,
        file_path: r.get(13)?,
    })
}
