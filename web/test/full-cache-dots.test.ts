import test from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

/**
 * 「全本缓存」漏章与圆点/失败可见性回归（2026-12-16 用户截图：155 章书第 51–60 章无绿点）。
 *
 * 根因：前端 all 模式只传 startIndex=0，不传 endIndex/count；后端 run_book_cache 把
 * 「count=None 且 end_index=None」当成自动预取的 30/5 章上限，于是全本缓存只覆盖前 30 章，
 * 且已缓存时 todo 为空直接 finish(ready)，中途/范围外缺章完全不可见。
 *
 * 本套件锁定修复契约：
 * 1) 前端 all 模式显式传整本范围；后端接口层把无范围请求归一化为整本（2000 章上限）。
 * 2) 手动请求并发到达时不静默丢弃，合并为更宽范围（pending queue）。
 * 3) 试读/登录墙旧缓存被清掉重抓；完成时按请求范围内的真实缓存表复核缺章并置 failed。
 * 4) 进度/状态记录总章数与请求范围（range 列迁移），重启续跑保留原范围而不是退回 30 章。
 * 5) 目录圆点继续取 `/api/bookshelf/cached-chapters` 的真实缓存表，阅读器抽屉可见 failed 错误。
 */

const here = path.dirname(fileURLToPath(import.meta.url))
const repo = path.resolve(here, '../..')
const read = (rel: string) => fs.readFileSync(path.join(repo, rel), 'utf8').replace(/\r\n/g, '\n')

const reader = read('web/src/ReaderScreen.tsx')
const shelfRoute = read('src/routes/shelf_tts.rs')
const mediaCache = read('src/services/media_cache.rs')
const dbCache = read('src/db/cache.rs')
const dbMod = read('src/db/mod.rs')

test('full cache - ReaderScreen all mode sends explicit full-book endIndex', () => {
  assert.ok(
    reader.includes("mode === 'all'") &&
      reader.includes('e = Math.max(0, currentBook.chapters.length - 1)'),
    'all 模式必须显式传 endIndex=最后一章，否则后端会按自动预取默认 30 章截断',
  )
})

test('full cache - shelf cache route normalizes omitted range to full-book ahead', () => {
  assert.ok(shelfRoute.includes('(None, None) => Some(ahead)'), '手动全本缓存必须把无范围请求归一化为整本 ahead')
  assert.ok(shelfRoute.includes('unwrap_or(2000)'), '全本默认跨度必须覆盖整本（2000 章）')
  assert.ok(shelfRoute.includes('let count = match (req.count, end_index)'), '路由必须显式计算归一化 count')
})

test('full cache - concurrent manual enqueue is merged instead of dropped', () => {
  assert.ok(mediaCache.includes('pending: Arc<DashMap<String, CachedBookRequest>>'), '必须持有合并后的待执行请求')
  assert.ok(mediaCache.includes('fn merge_cache_requests('), '必须合并范围（取并集）')
  assert.ok(mediaCache.includes('Some(prev) => merge_cache_requests(prev.value(), req)'), '运行中收到新请求必须合并入 pending')
  assert.ok(mediaCache.includes('let Some((_, next)) = this.pending.remove(&k_clone)'), '当前任务结束后必须继续执行 pending 请求')
})

test('full cache - locked preview cache entries are purged and refetched', () => {
  assert.ok(mediaCache.includes('short_cached_chapter_contents'), '必须检查短缓存正文')
  assert.ok(mediaCache.includes('is_locked_preview_content(&content)'), '必须识别试读/登录墙残留')
  assert.ok(mediaCache.includes('delete_book_content_cache_entry'), '试读残留必须从缓存表删除并重抓')
  assert.ok(dbCache.includes('and length(cast(content as blob)) < 600'), '短正文查询必须按 600 字阈值筛选')
})

test('full cache - post-run verification marks failed when scope chapters are missing', () => {
  assert.ok(mediaCache.includes('missing_in_scope'), '完成前必须按请求范围复核真实缓存表')
  assert.ok(mediaCache.includes('章未落库（首章：'), '缺章必须生成可见失败原因')
  assert.ok(mediaCache.includes('finish_book_cache(&req.source_id, &req.book_url, Some(total_chapters), error_message.as_deref())'), '必须写入总章数与失败原因')
})

test('full cache - status persists total/range for restart resume', () => {
  assert.ok(dbMod.includes('range_start integer, range_end integer'), '新建表必须含 range 列')
  assert.ok(dbMod.includes('ensure_col(db, "book_cache_status", &bcs, "range_start", "integer")'), '存量库必须迁移 range_start')
  assert.ok(dbMod.includes('ensure_col(db, "book_cache_status", &bcs, "range_end", "integer")'), '存量库必须迁移 range_end')
  assert.ok(dbCache.includes('select s.source_id, s.book_url, s.toc_url, c.range_start, c.range_end'), '续跑查询必须读回请求范围')
  assert.ok(dbCache.includes('end_index: range_end.and_then(|e| if e > 0 { Some(e - 1) } else { None })'), '续跑必须还原 end_index')
  assert.ok(dbCache.includes('total_chapters = coalesce(?8, book_cache_status.total_chapters)'), 'finish 必须更新总章数')
  assert.ok(dbCache.includes('select count(*) from book_chapter_index where source_id = ?1 and book_url = ?2'), 'cached_chapters 必须按目录章节口径统计，不能把目录外残留 URL 算进去')
})

test('full cache - toc dots read the real cache table and surface failed state', () => {
  assert.ok(reader.includes('api.getCachedChapters(currentBook.details.sourceId, currentBook.bookUrl)'), '圆点数据必须来自 cached-chapters 接口')
  assert.ok(reader.includes('cachedUrlsSet={cachedChapterUrls}'), '目录圆点必须使用接口返回的完整 URL 集合')
  assert.ok(reader.includes("cacheStatus.state === 'failed'"), '抽屉必须展示 failed 状态')
  assert.ok(reader.includes('drawer-cache-error'), '抽屉必须有可见失败提示条')
  for (const locale of ['zh-CN', 'zh-TW', 'en-US', 'ja-JP']) {
    const json = JSON.parse(read(`web/src/i18n/locales/${locale}.json`))
    assert.ok(json.reader.cacheFailedBanner && json.reader.cacheFailedBanner.trim().length > 0, `${locale} 必须提供 cacheFailedBanner 文案`)
  }
})
