/**
 * Offline Storage & Client-side Two-tier Cache Engine
 * Uses IndexedDB for rich structured offline chapter storage,
 * localStorage for bookshelf snapshots and offline reading progress queues.
 */

import { clearMangaManifests } from './mangaOffline'

export interface OfflineChapterRecord {
  key: string // `${sourceId}::${bookUrl}::${chapterUrl}`
  sourceId: string
  bookUrl: string
  chapterUrl: string
  title: string | null
  content: string
  cachedAt: number
  byteSize: number
}

export interface OfflineBookStat {
  sourceId: string
  bookUrl: string
  name?: string
  chapterCount: number
  totalBytes: number
}

export interface OfflineStorageStats {
  books: OfflineBookStat[]
  totalChapters: number
  totalBytes: number
}

export type OfflineTocChapter = {
  index: number
  title: string
  url: string
}

export interface OfflineTocRecord {
  key: string // `${sourceId}::${canonicalTocUrl}`
  sourceId: string
  bookUrl: string
  tocUrl: string
  chapters: OfflineTocChapter[]
  updatedAt: number
}

const DB_NAME = 'legado_offline_db'
const DB_VERSION = 2
const STORE_CHAPTERS = 'chapters'
const STORE_TOCS = 'tocs'

const SNAPSHOT_SHELF_KEY = 'legado_shelf_snapshot'
const OFFLINE_PROGRESS_QUEUE_KEY = 'legado_offline_progress_queue'
const LRU_EVICT_KEY = 'legado_lru_evict_enabled'
const OFFLINE_DB_OPEN_TIMEOUT_MS = 1500

let dbPromise: Promise<IDBDatabase> | null = null

function asError(value: unknown, fallback: string): Error {
  if (value instanceof Error) return value
  if (value && typeof value === 'object' && 'message' in value) {
    const message = String((value as { message?: unknown }).message ?? '')
    if (message) return new Error(message)
  }
  return new Error(fallback)
}

/**
 * 关闭并丢弃当前 IndexedDB 连接。
 * 供多标签版本升级/测试隔离后安全重建连接；调用后下一次访问会重新 open。
 */
export async function closeOfflineDb(): Promise<void> {
  const pending = dbPromise
  dbPromise = null
  if (!pending) return
  try {
    const db = await pending
    db.close?.()
  } catch {
    // 忽略旧连接关闭错误
  }
}

function openDb(): Promise<IDBDatabase> {
  if (dbPromise) return dbPromise
  if (typeof indexedDB === 'undefined') {
    // 不要把“当前环境无 IndexedDB”的拒绝缓存进 dbPromise：
    // 否则同进程后续测试/环境恢复后又拿到旧的 rejected promise。
    return Promise.reject(new Error('IndexedDB not supported in current environment'))
  }
  let pending!: Promise<IDBDatabase>
  pending = new Promise((resolve, reject) => {
    let settled = false
    let blockedTimer: ReturnType<typeof setTimeout> | null = null
    const fail = (err: unknown, fallback: string) => {
      if (settled) return
      settled = true
      if (blockedTimer) {
        clearTimeout(blockedTimer)
        blockedTimer = null
      }
      if (dbPromise === pending) dbPromise = null
      reject(asError(err, fallback))
    }

    let request: IDBOpenDBRequest
    try {
      request = indexedDB.open(DB_NAME, DB_VERSION)
    } catch (err) {
      fail(err, 'IndexedDB open failed')
      return
    }

    request.onupgradeneeded = () => {
      const db = request.result
      if (!db.objectStoreNames.contains(STORE_CHAPTERS)) {
        const store = db.createObjectStore(STORE_CHAPTERS, { keyPath: 'key' })
        store.createIndex('by_book', ['sourceId', 'bookUrl'], { unique: false })
        store.createIndex('by_cached_at', 'cachedAt', { unique: false })
      }
      if (!db.objectStoreNames.contains(STORE_TOCS)) {
        db.createObjectStore(STORE_TOCS, { keyPath: 'key' })
      }
    }
    request.onsuccess = () => {
      if (settled) {
        try { request.result?.close?.() } catch { /* ignore */ }
        return
      }
      settled = true
      if (blockedTimer) {
        clearTimeout(blockedTimer)
        blockedTimer = null
      }
      const db = request.result
      // 多标签 v1→v2 升级时旧连接必须主动让路，否则新标签的 open 会卡在 blocked。
      db.onversionchange = () => {
        try { db.close() } catch { /* ignore */ }
        if (dbPromise === pending) dbPromise = null
      }
      resolve(db)
    }
    request.onerror = () => fail(request.error, 'IndexedDB open failed')
    request.onblocked = () => {
      if (settled || blockedTimer) return
      // 旧标签迟迟不关闭时不能永久挂起（否则 api 的本地缓存 fallback 全失效）。
      blockedTimer = setTimeout(() => {
        fail(new Error('IndexedDB open blocked by another tab'), 'IndexedDB open blocked')
      }, OFFLINE_DB_OPEN_TIMEOUT_MS)
    }
  })
  dbPromise = pending
  return pending
}

/**
 * 章节缓存键格式保持 `${sourceId}::${bookUrl}::${chapterUrl}` 不变，
 * 以兼容老用户已离线缓存的 IndexedDB 记录；`::` 拼接歧义由读取时校验 record 三字段兜底。
 */
export function offlineChapterKey(sourceId: string, bookUrl: string, chapterUrl: string): string {
  return `${sourceId}::${bookUrl}::${chapterUrl}`
}

function makeChapterKey(sourceId: string, bookUrl: string, chapterUrl: string): string {
  return offlineChapterKey(sourceId, bookUrl, chapterUrl)
}

/**
 * 目录缓存 URL 规范：与服务端 `book_toc_cache` 的 `toc_url` 键保持一致，
 * 优先使用真实 tocUrl，缺失时才回退到 bookUrl。
 */
export function canonicalTocUrl(bookUrl: string, tocUrl?: string | null): string {
  return (tocUrl ?? '').trim() || (bookUrl ?? '').trim()
}

export function canonicalTocCacheKey(sourceId: string, bookUrl: string, tocUrl?: string | null): string {
  return `${(sourceId ?? '').trim()}::${canonicalTocUrl(bookUrl, tocUrl)}`
}

/**
 * Saves a chapter to client-side IndexedDB offline pool
 */
export async function putOfflineChapter(
  sourceId: string,
  bookUrl: string,
  chapterUrl: string,
  title: string | null,
  content: string
): Promise<void> {
  const db = await openDb()
  const key = makeChapterKey(sourceId, bookUrl, chapterUrl)
  const byteSize = new Blob([content]).size
  const record: OfflineChapterRecord = {
    key,
    sourceId,
    bookUrl,
    chapterUrl,
    title,
    content,
    cachedAt: Date.now(),
    byteSize,
  }

  return new Promise((resolve, reject) => {
    try {
      const tx = db.transaction(STORE_CHAPTERS, 'readwrite')
      const store = tx.objectStore(STORE_CHAPTERS)
      const req = store.put(record)
      req.onsuccess = () => resolve()
      req.onerror = () => {
        if (req.error && req.error.name === 'QuotaExceededError' && isLruEvictEnabled()) {
          // Attempt automatic LRU eviction and retry once
          void evictLruOfflineBooks(byteSize * 10).then(() => {
            const retryTx = db.transaction(STORE_CHAPTERS, 'readwrite')
            const retryReq = retryTx.objectStore(STORE_CHAPTERS).put(record)
            retryReq.onsuccess = () => resolve()
            retryReq.onerror = () => reject(retryReq.error)
          }).catch(reject)
        } else {
          reject(req.error)
        }
      }
    } catch (err) {
      reject(err)
    }
  })
}

/**
 * Retrieves a chapter from client-side IndexedDB offline pool
 */
export async function getOfflineChapter(
  sourceId: string,
  bookUrl: string,
  chapterUrl: string
): Promise<{ title: string | null; content: string } | null> {
  const db = await openDb()
  const key = makeChapterKey(sourceId, bookUrl, chapterUrl)

  return new Promise((resolve, reject) => {
    try {
      const tx = db.transaction(STORE_CHAPTERS, 'readonly')
      const store = tx.objectStore(STORE_CHAPTERS)
      const req = store.get(key)
      req.onsuccess = () => {
        const record = req.result as OfflineChapterRecord | undefined
        if (
          record &&
          record.content &&
          record.sourceId === sourceId &&
          record.bookUrl === bookUrl &&
          record.chapterUrl === chapterUrl
        ) {
          resolve({ title: record.title, content: record.content })
        } else {
          resolve(null)
        }
      }
      req.onerror = () => reject(req.error)
    } catch (err) {
      reject(err)
    }
  })
}

/**
 * Persists a book's chapter list (TOC) for local-first reading.
 * `updatedAt` is injectable so refresh/TTL behavior stays testable.
 */
export async function putCachedChapters(
  sourceId: string,
  bookUrl: string,
  chapters: OfflineTocChapter[],
  updatedAt = Date.now(),
  tocUrl?: string | null
): Promise<void> {
  const normalizedTocUrl = canonicalTocUrl(bookUrl, tocUrl)
  if (!sourceId || !normalizedTocUrl || !Array.isArray(chapters)) return
  const db = await openDb()
  const record: OfflineTocRecord = {
    key: canonicalTocCacheKey(sourceId, bookUrl, tocUrl),
    sourceId,
    bookUrl: (bookUrl ?? '').trim() || normalizedTocUrl,
    tocUrl: normalizedTocUrl,
    chapters,
    updatedAt,
  }

  return new Promise((resolve, reject) => {
    try {
      const tx = db.transaction(STORE_TOCS, 'readwrite')
      const store = tx.objectStore(STORE_TOCS)
      const req = store.put(record)
      let settled = false
      const fail = (err: unknown, fallback: string) => {
        if (settled) return
        settled = true
        reject(asError(err, fallback))
      }
      req.onerror = () => fail(req.error, 'put cached chapters failed')
      // 等整个事务提交完成再 resolve，避免“请求成功但事务未落盘”的假成功。
      tx.oncomplete = () => {
        if (settled) return
        settled = true
        resolve()
      }
      tx.onerror = () => fail(tx.error, 'put cached chapters transaction failed')
      tx.onabort = () => fail(tx.error, 'put cached chapters transaction aborted')
    } catch (err) {
      reject(err)
    }
  })
}

/**
 * Reads a book's locally cached chapter list.
 */
export async function getCachedChapters(
  sourceId: string,
  bookUrl: string,
  tocUrl?: string | null
): Promise<OfflineTocRecord | null> {
  const db = await openDb()
  const key = canonicalTocCacheKey(sourceId, bookUrl, tocUrl)

  return new Promise((resolve, reject) => {
    try {
      const tx = db.transaction(STORE_TOCS, 'readonly')
      const store = tx.objectStore(STORE_TOCS)
      const req = store.get(key)
      req.onsuccess = () => {
        const record = req.result as OfflineTocRecord | undefined
        resolve(record ?? null)
      }
      req.onerror = () => reject(req.error)
    } catch (err) {
      reject(err)
    }
  })
}

/**
 * Returns a Set of cached chapterUrls for a specific book in client IndexedDB
 */
export async function getOfflineChaptersSet(
  sourceId: string,
  bookUrl: string
): Promise<Set<string>> {
  const db = await openDb()

  return new Promise((resolve, reject) => {
    try {
      const tx = db.transaction(STORE_CHAPTERS, 'readonly')
      const store = tx.objectStore(STORE_CHAPTERS)
      const index = store.index('by_book')
      const range = IDBKeyRange.only([sourceId, bookUrl])
      const req = index.openCursor(range)
      const result = new Set<string>()

      req.onsuccess = () => {
        const cursor = req.result
        if (cursor) {
          const record = cursor.value as OfflineChapterRecord
          if (record && record.chapterUrl) {
            result.add(record.chapterUrl)
          }
          cursor.continue()
        } else {
          resolve(result)
        }
      }
      req.onerror = () => reject(req.error)
    } catch (err) {
      reject(err)
    }
  })
}

/**
 * Calculates storage stats across all offline books
 */
export async function getOfflineStorageStats(): Promise<OfflineStorageStats> {
  const db = await openDb()

  return new Promise((resolve, reject) => {
    try {
      const tx = db.transaction(STORE_CHAPTERS, 'readonly')
      const store = tx.objectStore(STORE_CHAPTERS)
      const req = store.openCursor()
      const bookMap = new Map<string, OfflineBookStat>()
      let totalChapters = 0
      let totalBytes = 0

      req.onsuccess = () => {
        const cursor = req.result
        if (cursor) {
          const record = cursor.value as OfflineChapterRecord
          const bookKey = `${record.sourceId}::${record.bookUrl}`
          const stat = bookMap.get(bookKey) || {
            sourceId: record.sourceId,
            bookUrl: record.bookUrl,
            chapterCount: 0,
            totalBytes: 0,
          }
          stat.chapterCount += 1
          const bytes = record.byteSize || (record.content?.length || 0) * 2
          stat.totalBytes += bytes
          bookMap.set(bookKey, stat)

          totalChapters += 1
          totalBytes += bytes
          cursor.continue()
        } else {
          resolve({
            books: Array.from(bookMap.values()),
            totalChapters,
            totalBytes,
          })
        }
      }
      req.onerror = () => reject(req.error)
    } catch (err) {
      reject(err)
    }
  })
}

/**
 * Clears offline chapters for a specific book
 */
export async function clearOfflineBook(sourceId: string, bookUrl: string, tocUrl?: string | null): Promise<number> {
  // 漫画的清单快照也要一起清：否则用户点了"清除本机缓存"，漫画那边还留着元数据，
  // 表现为「清不干净」（而且要等下一个人来问为什么）。SW 里的图片字节由 SW 自己的配额策略负责。
  void clearMangaManifests(sourceId, bookUrl)
  const db = await openDb()

  const removed = await new Promise<number>((resolve, reject) => {
    try {
      const tx = db.transaction(STORE_CHAPTERS, 'readwrite')
      const store = tx.objectStore(STORE_CHAPTERS)
      const index = store.index('by_book')
      const range = IDBKeyRange.only([sourceId, bookUrl])
      const req = index.openKeyCursor(range)
      const keysToDelete: IDBValidKey[] = []

      req.onsuccess = () => {
        const cursor = req.result
        if (cursor) {
          keysToDelete.push(cursor.primaryKey)
          cursor.continue()
        } else {
          for (const key of keysToDelete) {
            store.delete(key)
          }
          resolve(keysToDelete.length)
        }
      }
      req.onerror = () => reject(req.error)
    } catch (err) {
      reject(err)
    }
  })

  // 一并清理本地目录缓存；否则“清空缓存”后旧目录仍会本地秒开。
  await new Promise<void>((resolve, reject) => {
    try {
      const tx = db.transaction(STORE_TOCS, 'readwrite')
      const store = tx.objectStore(STORE_TOCS)
      const directKeys = new Set<string>([
        canonicalTocCacheKey(sourceId, bookUrl, tocUrl),
        canonicalTocCacheKey(sourceId, bookUrl),
      ])
      if (tocUrl) directKeys.add(canonicalTocCacheKey(sourceId, tocUrl))
      for (const key of directKeys) store.delete(key)

      const keysToDelete = new Set<string>()
      const cursorReq = store.openCursor()
      cursorReq.onsuccess = () => {
        const cursor = cursorReq.result
        if (cursor) {
          const record = cursor.value as OfflineTocRecord | undefined
          if (
            record &&
            record.sourceId === sourceId &&
            (record.bookUrl === bookUrl ||
              record.tocUrl === bookUrl ||
              (tocUrl && (record.bookUrl === tocUrl || record.tocUrl === tocUrl)))
          ) {
            keysToDelete.add(record.key ?? String(cursor.primaryKey))
          }
          cursor.continue()
        } else {
          for (const key of keysToDelete) store.delete(key)
        }
      }
      cursorReq.onerror = () => {
        try { tx.abort?.() } catch { /* ignore */ }
      }
      tx.oncomplete = () => resolve()
      tx.onerror = () => reject(asError(tx.error, 'clear cached chapters transaction failed'))
      tx.onabort = () => reject(asError(tx.error, 'clear cached chapters transaction aborted'))
    } catch (err) {
      reject(err)
    }
  })

  return removed
}

/**
 * Clears all offline chapters
 */
export async function clearAllOffline(): Promise<void> {
  // 同 clearOfflineBook：本机"全部清空"必须把漫画清单快照一起带走
  void clearMangaManifests()
  const db = await openDb()

  await new Promise<void>((resolve, reject) => {
    try {
      const tx = db.transaction(STORE_CHAPTERS, 'readwrite')
      const store = tx.objectStore(STORE_CHAPTERS)
      store.clear()
      tx.oncomplete = () => resolve()
      tx.onerror = () => reject(asError(tx.error, 'clear offline chapters transaction failed'))
      tx.onabort = () => reject(asError(tx.error, 'clear offline chapters transaction aborted'))
    } catch (err) {
      reject(err)
    }
  })
  await new Promise<void>((resolve, reject) => {
    try {
      const tx = db.transaction(STORE_TOCS, 'readwrite')
      tx.objectStore(STORE_TOCS).clear()
      tx.oncomplete = () => resolve()
      tx.onerror = () => reject(asError(tx.error, 'clear cached chapters transaction failed'))
      tx.onabort = () => reject(asError(tx.error, 'clear cached chapters transaction aborted'))
    } catch (err) {
      reject(err)
    }
  })
}

/**
 * Automatic LRU Eviction: Removes oldest cached books when storage is tight
 */
export async function evictLruOfflineBooks(targetBytesToFree = 10 * 1024 * 1024): Promise<number> {
  const stats = await getOfflineStorageStats()
  if (stats.books.length <= 1) return 0

  let freed = 0
  for (const book of stats.books) {
    if (freed >= targetBytesToFree) break
    const count = await clearOfflineBook(book.sourceId, book.bookUrl)
    if (count > 0) {
      freed += book.totalBytes
    }
  }
  return freed
}

export function isLruEvictEnabled(): boolean {
  try {
    return localStorage.getItem(LRU_EVICT_KEY) === 'true'
  } catch {
    return false
  }
}

export function setLruEvictEnabled(enabled: boolean): void {
  try {
    localStorage.setItem(LRU_EVICT_KEY, enabled ? 'true' : 'false')
  } catch {
    // ignore
  }
}

/**
 * Bookshelf Snapshot for instant offline display
 */
export function saveShelfSnapshot(items: any[]): void {
  try {
    localStorage.setItem(SNAPSHOT_SHELF_KEY, JSON.stringify({
      items,
      updatedAt: Date.now(),
    }))
  } catch {
    // ignore
  }
}

export function getShelfSnapshot(): any[] | null {
  try {
    const raw = localStorage.getItem(SNAPSHOT_SHELF_KEY)
    if (!raw) return null
    const parsed = JSON.parse(raw)
    return Array.isArray(parsed?.items) ? parsed.items : null
  } catch {
    return null
  }
}

/**
 * Offline Reading Progress Queue
 */
export interface OfflineProgressItem {
  sourceId: string
  bookUrl: string
  chapterUrl: string
  chapterIndex: number
  scrollPosition: number
  updatedAt: number
}

export function enqueueOfflineProgress(progress: OfflineProgressItem): void {
  try {
    const raw = localStorage.getItem(OFFLINE_PROGRESS_QUEUE_KEY)
    const queue: OfflineProgressItem[] = raw ? JSON.parse(raw) : []
    // Remove older entries for same book
    const filtered = queue.filter(
      (item) => !(item.sourceId === progress.sourceId && item.bookUrl === progress.bookUrl)
    )
    filtered.push(progress)
    localStorage.setItem(OFFLINE_PROGRESS_QUEUE_KEY, JSON.stringify(filtered))
  } catch {
    // ignore
  }
}

export async function flushOfflineProgress(
  sendProgressApi: (item: OfflineProgressItem) => Promise<any>
): Promise<number> {
  try {
    const raw = localStorage.getItem(OFFLINE_PROGRESS_QUEUE_KEY)
    if (!raw) return 0
    const queue: OfflineProgressItem[] = JSON.parse(raw)
    if (!queue.length) return 0

    let flushedCount = 0
    const remaining: OfflineProgressItem[] = []

    for (const item of queue) {
      try {
        await sendProgressApi(item)
        flushedCount++
      } catch {
        remaining.push(item)
      }
    }

    if (remaining.length > 0) {
      localStorage.setItem(OFFLINE_PROGRESS_QUEUE_KEY, JSON.stringify(remaining))
    } else {
      localStorage.removeItem(OFFLINE_PROGRESS_QUEUE_KEY)
    }

    return flushedCount
  } catch {
    return 0
  }
}

/**
 * 4-concurrency sliding window offline chapter downloader
 */
export async function downloadChaptersToOffline(
  sourceId: string,
  bookUrl: string,
  chapters: Array<{ index: number; title: string; url: string }>,
  fetchChapterContent: (chapterUrl: string) => Promise<{ title?: string | null; content: string }>,
  onProgress?: (completed: number, total: number) => void,
  signal?: AbortSignal
): Promise<{ successful: number; failed: number }> {
  const existingSet = await getOfflineChaptersSet(sourceId, bookUrl)
  const remaining = chapters.filter((c) => !existingSet.has(c.url))
  const total = remaining.length

  if (total === 0) {
    onProgress?.(chapters.length, chapters.length)
    return { successful: 0, failed: 0 }
  }

  const CONCURRENCY = 4
  let completed = 0
  let successful = 0
  let failed = 0
  let currentIndex = 0

  const runWorker = async (): Promise<void> => {
    while (currentIndex < remaining.length) {
      if (signal?.aborted) break
      const item = remaining[currentIndex++]
      if (!item) break

      try {
        const result = await fetchChapterContent(item.url)
        if (result && result.content) {
          await putOfflineChapter(sourceId, bookUrl, item.url, result.title || item.title, result.content)
          successful++
        } else {
          failed++
        }
      } catch (err) {
        if (signal?.aborted) break
        failed++
      } finally {
        completed++
        onProgress?.(existingSet.size + completed, chapters.length)
      }
    }
  }

  const workers = Array.from({ length: Math.min(CONCURRENCY, remaining.length) }, () => runWorker())
  await Promise.all(workers)

  return { successful, failed }
}
