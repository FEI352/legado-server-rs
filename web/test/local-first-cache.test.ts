import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import {
  api,
  subscribeTocRefreshed,
  type TocRefreshedEvent,
} from '../src/api'
import {
  putOfflineChapter,
  getOfflineChapter,
  putCachedChapters,
  getCachedChapters,
  clearOfflineBook,
  clearAllOffline,
  closeOfflineDb,
  offlineChapterKey,
  canonicalTocCacheKey,
} from '../src/offlineStorage'

/**
 * 本地优先阅读缓存回归测试。
 *
 * 每个用例使用独立的可编程 IndexedDB mock，覆盖：
 * - P1-1 多标签 blocked 超时降级、versionchange 主动让路、事务完成/清理 tocs
 * - P1-2 后台同步 generation 守卫与 in-flight 去重
 * - P1-3 后台同步写回后的订阅回调与退订
 * - P1-4 bookUrl/tocUrl 统一到服务端 book_toc_cache 的 toc key
 * - P1-5 正文强刷覆盖与慢旧响应不覆写新结果
 */

type MockOpenBehavior = { blockedFirstOpen?: boolean }

function createMockIDB(options?: MockOpenBehavior) {
  const data = new Map<string, Map<string, any>>()
  data.set('chapters', new Map())
  data.set('tocs', new Map())
  const openedDbs: any[] = []
  let openCalls = 0

  class MockRequest {
    result: any = null
    error: any = null
    onsuccess: ((e: any) => void) | null = null
    onerror: ((e: any) => void) | null = null
    onblocked: ((e: any) => void) | null = null
    onupgradeneeded: ((e: any) => void) | null = null
  }

  class MockTransaction {
    store: any = null
    pending = 0
    done = false
    completeTimer: ReturnType<typeof setTimeout> | null = null
    oncomplete: ((e: any) => void) | null = null
    onerror: ((e: any) => void) | null = null
    onabort: ((e: any) => void) | null = null
    constructor(public storeName: string) {}
    objectStore() {
      return this.store
    }
    track() {
      this.pending += 1
      if (this.completeTimer) {
        clearTimeout(this.completeTimer)
        this.completeTimer = null
      }
    }
    release() {
      this.pending = Math.max(0, this.pending - 1)
      if (this.pending === 0) this.scheduleComplete()
    }
    scheduleComplete() {
      if (this.completeTimer || this.done) return
      this.completeTimer = setTimeout(() => {
        this.completeTimer = null
        if (!this.done && this.pending === 0) {
          this.done = true
          this.oncomplete?.({ target: this })
        }
      }, 0)
    }
    abort() {
      if (this.done) return
      this.done = true
      this.onabort?.({ target: this })
    }
  }

  function makeCursor(records: Array<{ value: any; primaryKey: any }>, req: MockRequest, tx: MockTransaction) {
    let index = 0
    const cursor = {
      get value() { return records[index]?.value },
      get primaryKey() { return records[index]?.primaryKey },
      continue() {
        index += 1
        tx.track()
        setTimeout(() => {
          req.result = index < records.length ? cursor : null
          req.onsuccess?.({ target: req })
          tx.release()
        }, 0)
      },
      delete() {
        // clearOfflineBook 会收集 key 后统一 store.delete，这里无需实现 cursor.delete
      },
    }
    return cursor
  }

  function makeObjectStore(storeName: string, tx: MockTransaction) {
    const map = data.get(storeName)!
    const openCursor = (range?: unknown) => {
      const req = new MockRequest()
      const records = Array.from(map.values())
        .filter(record => {
          if (Array.isArray(range) && range.length === 2) {
            return record?.sourceId === range[0] && record?.bookUrl === range[1]
          }
          return true
        })
        .map(record => ({
          value: record,
          primaryKey: record?.key ?? `${record?.sourceId}_${record?.bookUrl}_${record?.chapterUrl}`,
        }))
      tx.track()
      setTimeout(() => {
        req.result = records.length ? makeCursor(records, req, tx) : null
        req.onsuccess?.({ target: req })
        tx.release()
      }, 0)
      return req
    }
    return {
      put(value: any) {
        const req = new MockRequest()
        const key = String(value?.key)
        map.set(key, value)
        req.result = key
        tx.track()
        setTimeout(() => {
          req.onsuccess?.({ target: req })
          tx.release()
        }, 0)
        return req
      },
      get(key: any) {
        const req = new MockRequest()
        req.result = map.get(String(key))
        tx.track()
        setTimeout(() => {
          req.onsuccess?.({ target: req })
          tx.release()
        }, 0)
        return req
      },
      delete(key: any) {
        const req = new MockRequest()
        map.delete(String(key))
        tx.track()
        setTimeout(() => {
          req.onsuccess?.({ target: req })
          tx.release()
        }, 0)
        return req
      },
      clear() {
        const req = new MockRequest()
        map.clear()
        tx.track()
        setTimeout(() => {
          req.onsuccess?.({ target: req })
          tx.release()
        }, 0)
        return req
      },
      index(_name: string) {
        return {
          openCursor: (range?: unknown) => openCursor(range),
          openKeyCursor: (range?: unknown) => openCursor(range),
        }
      },
      openCursor,
    }
  }

  class MockDatabase {
    closed = 0
    onversionchange: ((e: any) => void) | null = null
    objectStoreNames = {
      contains: (name: string) => data.has(name),
    }
    createObjectStore(name: string) {
      if (!data.has(name)) data.set(name, new Map())
      return {}
    }
    transaction(name: string) {
      if (!data.has(name)) data.set(name, new Map())
      const tx = new MockTransaction(name)
      tx.store = makeObjectStore(name, tx)
      return tx
    }
    close() {
      this.closed += 1
    }
  }

  const factory = {
    open(_name: string, _version?: number) {
      openCalls += 1
      const req = new MockRequest()
      if (options?.blockedFirstOpen && openCalls === 1) {
        // 模拟另一个标签页占着旧连接，升级请求永远收不到 success
        setTimeout(() => req.onblocked?.({ target: req }), 0)
        return req
      }
      const db = new MockDatabase()
      openedDbs.push(db)
      req.result = db
      setTimeout(() => req.onsuccess?.({ target: req }), 0)
      return req
    },
  }

  return {
    factory,
    data,
    openedDbs,
    get openCalls() { return openCalls },
  }
}

let activeMock: ReturnType<typeof createMockIDB> | null = null

async function setupTestDb(options?: MockOpenBehavior) {
  await closeOfflineDb()
  activeMock = createMockIDB(options)
  ;(globalThis as any).indexedDB = activeMock.factory
  ;(globalThis as any).IDBKeyRange = { only: (value: any) => value }
  return activeMock
}

let uniqueSeq = 0
function uniqueId(prefix: string): string {
  uniqueSeq += 1
  return `${prefix}-${Date.now()}-${uniqueSeq}`
}

function jsonResponse(data: unknown): Response {
  return new Response(JSON.stringify(data), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  })
}

type FetchCall = { url: string; method?: string; body?: any; cache?: RequestCache }

function mockFetch(handler: (call: FetchCall) => Response | Promise<Response>) {
  const calls: FetchCall[] = []
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const call: FetchCall = {
      url: String(input),
      method: init?.method,
      body: init?.body ? JSON.parse(String(init.body)) : undefined,
      cache: init?.cache,
    }
    calls.push(call)
    return handler(call)
  }) as typeof fetch
  return {
    calls,
    restore: () => {
      globalThis.fetch = originalFetch
    },
  }
}

const tick = (ms = 30) => new Promise(resolve => setTimeout(resolve, ms))

const tocA = [
  { index: 0, title: '第一章 本地', url: 'https://example.test/chapter/1' },
  { index: 1, title: '第二章 本地', url: 'https://example.test/chapter/2' },
]
const tocB = [
  ...tocA,
  { index: 2, title: '第三章 云端新增', url: 'https://example.test/chapter/3' },
]
const tocC = [
  ...tocA,
  { index: 2, title: '第三章 强刷新增', url: 'https://example.test/chapter/3b' },
  { index: 3, title: '第四章 强刷新增', url: 'https://example.test/chapter/4b' },
]

test('local-first content - IndexedDB hit skips network', async () => {
  await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  const chapterUrl = uniqueId('ch')
  await putOfflineChapter(sourceId, bookUrl, chapterUrl, '本地标题', '本地已缓存正文内容')

  const fetchState = mockFetch(() => {
    throw new Error('network should not be called on local cache hit')
  })
  try {
    const res = await api.content(sourceId, chapterUrl, bookUrl)
    assert.equal(fetchState.calls.length, 0, '本地命中不得发起网络请求')
    assert.equal(res.title, '本地标题')
    assert.equal(res.content, '本地已缓存正文内容')
  } finally {
    fetchState.restore()
  }
})

test('local-first content - miss fetches cloud and writes back IndexedDB', async () => {
  await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  const chapterUrl = uniqueId('ch')
  const cloudContent = '云端取回的正文内容'
  const fetchState = mockFetch((call) => {
    assert.equal(call.url, '/api/books/content')
    return jsonResponse({ title: '云端标题', content: cloudContent })
  })
  try {
    const res = await api.content(sourceId, chapterUrl, bookUrl)
    assert.equal(res.content, cloudContent)
    assert.equal(fetchState.calls.length, 1, '未命中应请求云端')
    await tick()
    const cached = await getOfflineChapter(sourceId, bookUrl, chapterUrl)
    assert.equal(cached?.title, '云端标题')
    assert.equal(cached?.content, cloudContent, '云端正文应回写本地')

    const again = await api.content(sourceId, chapterUrl, bookUrl)
    assert.equal(again.content, cloudContent)
    assert.equal(fetchState.calls.length, 1, '回写后再次打开应直接命中本地')
  } finally {
    fetchState.restore()
  }
})

test('local-first content - force refresh bypasses cache and overwrites it', async () => {
  await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  const chapterUrl = uniqueId('ch')
  await putOfflineChapter(sourceId, bookUrl, chapterUrl, '旧标题', '旧本地正文')
  const freshContent = '强刷后的云端正文'
  const fetchState = mockFetch(() => jsonResponse({ title: '新标题', content: freshContent }))
  try {
    const res = await api.content(sourceId, chapterUrl, bookUrl, undefined, { forceRefresh: true })
    assert.equal(fetchState.calls.length, 1, 'forceRefresh 应绕过本地缓存')
    assert.equal(res.content, freshContent)
    await tick()
    const cached = await getOfflineChapter(sourceId, bookUrl, chapterUrl)
    assert.equal(cached?.content, freshContent, '强刷成功后应覆盖本地缓存')
    assert.equal(cached?.title, '新标题')

    const chapterUrl2 = uniqueId('ch')
    await putOfflineChapter(sourceId, bookUrl, chapterUrl2, '旧标题2', '旧本地正文2')
    const res2 = await api.content(sourceId, chapterUrl2, bookUrl, { refresh: true })
    assert.equal(fetchState.calls.length, 2, 'refresh 别名同样应绕过缓存')
    assert.equal(res2.content, freshContent)
  } finally {
    fetchState.restore()
  }
})

test('local-first content - preview wall and errors never pollute cache', async () => {
  await setupTestDb()

  // ① IndexedDB 里已有试读墙占位正文：必须视为未命中并回源
  {
    const sourceId = uniqueId('src')
    const bookUrl = uniqueId('book')
    const chapterUrl = uniqueId('ch')
    await putOfflineChapter(sourceId, bookUrl, chapterUrl, '占位', '登录后阅读全文')
    const fetchState = mockFetch(() => jsonResponse({ title: '正确标题', content: '真实的云端正文' }))
    try {
      const res = await api.content(sourceId, chapterUrl, bookUrl)
      assert.equal(fetchState.calls.length, 1, '试读墙缓存不得被视为有效命中')
      assert.equal(res.content, '真实的云端正文')
      await tick()
      const cached = await getOfflineChapter(sourceId, bookUrl, chapterUrl)
      assert.equal(cached?.content, '真实的云端正文')
    } finally {
      fetchState.restore()
    }
  }

  // ② 云端返回试读墙：可以返回给调用方，但绝不能写入索引库
  {
    const sourceId = uniqueId('src')
    const bookUrl = uniqueId('book')
    const chapterUrl = uniqueId('ch')
    const fetchState = mockFetch(() => jsonResponse({ title: '试读', content: '试读结束' }))
    try {
      const res = await api.content(sourceId, chapterUrl, bookUrl)
      assert.equal(res.content, '试读结束')
      await tick()
      assert.equal(await getOfflineChapter(sourceId, bookUrl, chapterUrl), null, '试读墙不得污染缓存')
      await api.content(sourceId, chapterUrl, bookUrl)
      assert.equal(fetchState.calls.length, 2, '未污染缓存时下次仍应回源')
    } finally {
      fetchState.restore()
    }
  }

  // ③ 网络错误/HTTP 错误：拒绝请求且不写缓存
  {
    const sourceId = uniqueId('src')
    const bookUrl = uniqueId('book')
    const chapterUrl = uniqueId('ch')
    const fetchState = mockFetch(() => new Response(JSON.stringify({ message: '上游失败' }), {
      status: 502,
      headers: { 'Content-Type': 'application/json' },
    }))
    try {
      await assert.rejects(() => api.content(sourceId, chapterUrl, bookUrl))
      await tick()
      assert.equal(await getOfflineChapter(sourceId, bookUrl, chapterUrl), null, '错误响应不得污染缓存')
    } finally {
      fetchState.restore()
    }
  }
})

test('local-first content - slow old response cannot overwrite newer force refresh', async () => {
  await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  const chapterUrl = uniqueId('ch')
  let resolveSlow: ((value: Response) => void) | null = null
  let calls = 0
  const fetchState = mockFetch(() => {
    calls += 1
    if (calls === 1) {
      return new Promise<Response>(resolve => { resolveSlow = resolve })
    }
    return jsonResponse({ title: '新标题', content: '新强刷正文' })
  })
  try {
    const slow = api.content(sourceId, chapterUrl, bookUrl)
    await tick(20)
    assert.equal(calls, 1)
    const fresh = await api.content(sourceId, chapterUrl, bookUrl, undefined, { forceRefresh: true })
    assert.equal(fresh.content, '新强刷正文')
    await tick(20)
    assert.equal((await getOfflineChapter(sourceId, bookUrl, chapterUrl))?.content, '新强刷正文')

    resolveSlow!(jsonResponse({ title: '旧标题', content: '旧慢响应正文' }))
    const slowRes = await slow
    assert.equal(slowRes.content, '旧慢响应正文')
    await tick(30)
    const cached = await getOfflineChapter(sourceId, bookUrl, chapterUrl)
    assert.equal(cached?.content, '新强刷正文', '慢旧响应不得覆写新强刷结果')
  } finally {
    fetchState.restore()
  }
})

test('local-first content - legacy :: key remains readable and mismatched record is ignored', async () => {
  const mock = await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  const chapterUrl = uniqueId('ch')
  const key = offlineChapterKey(sourceId, bookUrl, chapterUrl)
  assert.equal(key, `${sourceId}::${bookUrl}::${chapterUrl}`, '章节键格式必须保持兼容')

  mock.data.get('chapters')!.set(key, {
    key, sourceId, bookUrl, chapterUrl, title: '老缓存', content: '老用户已缓存正文',
    cachedAt: Date.now(), byteSize: 10,
  })
  assert.equal((await getOfflineChapter(sourceId, bookUrl, chapterUrl))?.content, '老用户已缓存正文')

  // 模拟 :: 拼接碰撞：键相同但 record 三字段不匹配时必须按未命中处理
  mock.data.get('chapters')!.set(key, {
    key, sourceId, bookUrl, chapterUrl: 'other-chapter', title: '错误', content: '别的章节正文',
    cachedAt: Date.now(), byteSize: 10,
  })
  assert.equal(await getOfflineChapter(sourceId, bookUrl, chapterUrl), null)
})

test('local-first toc - fresh IndexedDB hit skips network', async () => {
  await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  await putCachedChapters(sourceId, bookUrl, tocA)

  const fetchState = mockFetch(() => {
    throw new Error('network should not be called for fresh cached TOC')
  })
  try {
    const chapters = await api.chapters(sourceId, bookUrl)
    assert.deepEqual(chapters, tocA)
    assert.equal(fetchState.calls.length, 0, '5 分钟内本地目录命中不得发起网络请求')
  } finally {
    fetchState.restore()
  }
})

test('local-first toc - miss fetches cloud and writes back IndexedDB', async () => {
  await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  const fetchState = mockFetch((call) => {
    assert.equal(call.url, '/api/books/chapters')
    assert.equal(call.method, 'POST')
    assert.equal(call.body?.refresh, undefined)
    return jsonResponse(tocB)
  })
  try {
    const chapters = await api.chapters(sourceId, bookUrl)
    assert.deepEqual(chapters, tocB)
    assert.equal(fetchState.calls.length, 1)
    const cached = await getCachedChapters(sourceId, bookUrl)
    assert.deepEqual(cached?.chapters, tocB)
  } finally {
    fetchState.restore()
  }
})

test('local-first toc - stale cache returns immediately then silently syncs in background', async () => {
  await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  await putCachedChapters(sourceId, bookUrl, tocA, Date.now() - 6 * 60 * 1000)

  const fetchState = mockFetch((call) => {
    assert.equal(call.url, '/api/books/chapters')
    assert.equal(call.method, 'POST')
    assert.equal(call.body?.refresh, undefined, '后台校验应走普通增量请求，不能强刷')
    return jsonResponse(tocB)
  })
  try {
    const instant = await api.chapters(sourceId, bookUrl)
    assert.deepEqual(instant, tocA, '过期目录也应先秒开旧本地缓存')
    assert.equal(fetchState.calls.length, 0, '后台同步不应阻塞本次返回')
    await tick(60)
    assert.equal(fetchState.calls.length, 1, '过期后应静默发起一次云端校验')
    const cached = await getCachedChapters(sourceId, bookUrl)
    assert.deepEqual(cached?.chapters, tocB, '后台校验结果应写回本地')
    assert.ok(cached && Date.now() - cached.updatedAt < 60_000, '写回后更新时间应刷新')
  } finally {
    fetchState.restore()
  }
})

test('local-first toc - concurrent background syncs are deduped per canonical key', async () => {
  await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  const tocUrl = uniqueId('toc')
  await putCachedChapters(sourceId, bookUrl, tocA, Date.now() - 6 * 60 * 1000, tocUrl)

  let resolveBackground: ((value: Response) => void) | null = null
  let normalCalls = 0
  const fetchState = mockFetch((call) => {
    if (!call.body?.refresh) {
      normalCalls += 1
      return new Promise<Response>(resolve => { resolveBackground = resolve })
    }
    return jsonResponse(tocB)
  })
  try {
    const [first, second] = await Promise.all([
      api.chapters(sourceId, bookUrl, undefined, { tocUrl }),
      api.chapters(sourceId, bookUrl, undefined, { tocUrl }),
    ])
    assert.deepEqual(first, tocA)
    assert.deepEqual(second, tocA)
    await tick(30)
    assert.equal(normalCalls, 1, '同 canonical key 的后台校验必须去重为一次请求')
    resolveBackground!(jsonResponse(tocB))
    await tick(60)
    assert.deepEqual((await getCachedChapters(sourceId, bookUrl, tocUrl))?.chapters, tocB)
  } finally {
    fetchState.restore()
  }
})

test('local-first toc - slow background sync cannot overwrite newer explicit refresh', async () => {
  await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  const tocUrl = uniqueId('toc')
  await putCachedChapters(sourceId, bookUrl, tocA, Date.now() - 6 * 60 * 1000, tocUrl)

  let resolveBackground: ((value: Response) => void) | null = null
  let backgroundCalls = 0
  const fetchState = mockFetch((call) => {
    if (call.body?.refresh) return jsonResponse(tocC)
    backgroundCalls += 1
    return new Promise<Response>(resolve => { resolveBackground = resolve })
  })
  try {
    const instant = await api.chapters(sourceId, bookUrl, undefined, { tocUrl })
    assert.deepEqual(instant, tocA)
    await tick(20)
    assert.equal(backgroundCalls, 1)

    const refreshed = await api.refreshChapters(sourceId, bookUrl, tocUrl)
    assert.deepEqual(refreshed, tocC)
    assert.deepEqual((await getCachedChapters(sourceId, bookUrl, tocUrl))?.chapters, tocC)

    resolveBackground!(jsonResponse(tocB))
    await tick(60)
    assert.deepEqual(
      (await getCachedChapters(sourceId, bookUrl, tocUrl))?.chapters,
      tocC,
      'generation 过期的慢后台响应不得覆盖新强刷结果',
    )
  } finally {
    fetchState.restore()
  }
})

test('local-first toc - background sync notifies subscribers after write and unsubscribe works', async () => {
  await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  const tocUrl = uniqueId('toc')
  await putCachedChapters(sourceId, bookUrl, tocA, Date.now() - 6 * 60 * 1000, tocUrl)

  const events: TocRefreshedEvent[] = []
  const unsubscribe = subscribeTocRefreshed(event => { events.push(event) })
  const fetchState = mockFetch((call) => {
    assert.equal(call.url, '/api/books/chapters')
    return jsonResponse(tocB)
  })
  try {
    const instant = await api.chapters(sourceId, bookUrl, undefined, { tocUrl })
    assert.deepEqual(instant, tocA)
    await tick(80)
    assert.equal(fetchState.calls.length, 1)
    assert.equal(events.length, 1, '后台写回成功后应触发一次订阅回调')
    assert.equal(events[0].sourceId, sourceId)
    assert.equal(events[0].tocUrl, tocUrl, '回调应携带规范化 tocUrl')
    assert.deepEqual(events[0].chapters, tocB)
    assert.deepEqual((await getCachedChapters(sourceId, bookUrl, tocUrl))?.chapters, tocB, '回调前应已写入 IndexedDB')

    unsubscribe()
    const bookUrl2 = uniqueId('book')
    const tocUrl2 = uniqueId('toc')
    await putCachedChapters(sourceId, bookUrl2, tocA, Date.now() - 6 * 60 * 1000, tocUrl2)
    await api.chapters(sourceId, bookUrl2, undefined, { tocUrl: tocUrl2 })
    await tick(80)
    assert.equal(fetchState.calls.length, 2)
    assert.equal(events.length, 1, '取消订阅后不再收到后台更新事件')
  } finally {
    unsubscribe()
    fetchState.restore()
  }
})

test('local-first toc - explicit refresh bypasses local cache and overwrites it', async () => {
  await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  await putCachedChapters(sourceId, bookUrl, tocA)

  const fetchState = mockFetch((call) => {
    assert.equal(call.url, '/api/books/chapters')
    assert.equal(call.body?.refresh, true, '显式刷新必须带 refresh: true')
    return jsonResponse(tocB)
  })
  try {
    const refreshed = await api.refreshChapters(sourceId, bookUrl)
    assert.deepEqual(refreshed, tocB)
    assert.equal(fetchState.calls.length, 1, '显式刷新必须绕过本地缓存同步回源')
    const cached = await getCachedChapters(sourceId, bookUrl)
    assert.deepEqual(cached?.chapters, tocB, '显式刷新成功应覆盖本地目录')

    const next = await api.chapters(sourceId, bookUrl)
    assert.deepEqual(next, tocB)
    assert.equal(fetchState.calls.length, 1, '覆盖后的新目录应直接本地命中')

    const forced = await api.chapters(sourceId, bookUrl, undefined, { refresh: true })
    assert.deepEqual(forced, tocB)
    assert.equal(fetchState.calls.length, 2, 'chapters 的 refresh 选项同样应绕过缓存')
  } finally {
    fetchState.restore()
  }
})

test('local-first toc - unifies bookUrl/tocUrl to server toc key across shelf open and reader refresh', async () => {
  await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  const tocUrl = uniqueId('toc')
  assert.equal(canonicalTocCacheKey(sourceId, bookUrl, tocUrl), canonicalTocCacheKey(sourceId, tocUrl))
  assert.notEqual(canonicalTocCacheKey(sourceId, bookUrl, tocUrl), canonicalTocCacheKey(sourceId, bookUrl))
  await putCachedChapters(sourceId, bookUrl, tocA, Date.now(), tocUrl)

  const fetchState = mockFetch(() => {
    throw new Error('same canonical key should hit local cache without network')
  })
  try {
    const shelfStyle = await api.chapters(sourceId, tocUrl)
    assert.deepEqual(shelfStyle, tocA)
    const readerStyle = await api.chapters(sourceId, bookUrl, undefined, { tocUrl })
    assert.deepEqual(readerStyle, tocA)
    assert.equal(fetchState.calls.length, 0)
  } finally {
    fetchState.restore()
  }

  const refreshState = mockFetch((call) => {
    assert.equal(call.url, '/api/books/chapters')
    assert.equal(call.body?.bookUrl, tocUrl, '发往服务端的 bookUrl 必须是规范 tocUrl')
    assert.equal(call.body?.refresh, true)
    return jsonResponse(tocB)
  })
  try {
    const refreshed = await api.refreshChapters(sourceId, bookUrl, tocUrl)
    assert.deepEqual(refreshed, tocB)
    assert.equal(refreshState.calls.length, 1)
    const viaShelfKey = await api.chapters(sourceId, tocUrl)
    assert.deepEqual(viaShelfKey, tocB)
    assert.equal(refreshState.calls.length, 1)
  } finally {
    refreshState.restore()
  }
})

test('local-first cache - clearOfflineBook and clearAllOffline remove cached TOCs', async () => {
  await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  const tocUrl = uniqueId('toc')
  const chapterUrl = uniqueId('ch')
  await putOfflineChapter(sourceId, bookUrl, chapterUrl, '第一章', '本地正文')
  await putCachedChapters(sourceId, bookUrl, tocA, Date.now(), tocUrl)
  assert.ok(await getCachedChapters(sourceId, bookUrl, tocUrl))

  const removed = await clearOfflineBook(sourceId, bookUrl)
  assert.equal(removed, 1)
  assert.equal(await getCachedChapters(sourceId, bookUrl, tocUrl), null, 'clearOfflineBook 必须一并清理 tocs')

  const otherBook = uniqueId('book')
  const otherToc = uniqueId('toc')
  await putCachedChapters(sourceId, otherBook, tocB, Date.now(), otherToc)
  assert.ok(await getCachedChapters(sourceId, otherBook, otherToc))
  await clearAllOffline()
  assert.equal(await getCachedChapters(sourceId, otherBook, otherToc), null, 'clearAllOffline 必须清空 tocs')
  assert.equal(await getOfflineChapter(sourceId, bookUrl, chapterUrl), null)
})

test('local-first cache - blocked open times out, clears dbPromise, and api falls back to cloud', async () => {
  const mock = await setupTestDb({ blockedFirstOpen: true })
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  const tocUrl = uniqueId('toc')
  const cloudChapters = [{ index: 0, title: '云端章节', url: 'https://example.test/cloud/1' }]
  const fetchState = mockFetch((call) => {
    assert.equal(call.url, '/api/books/chapters')
    return jsonResponse(cloudChapters)
  })
  try {
    const started = Date.now()
    const chapters = await api.chapters(sourceId, bookUrl, undefined, { tocUrl })
    assert.ok(Date.now() - started >= 1000, 'blocked open 必须等待超时后降级，不能永久挂起')
    assert.deepEqual(chapters, cloudChapters)
    assert.equal(fetchState.calls.length, 1, 'IndexedDB blocked 后 api 应回源云端')
    assert.equal(mock.openCalls, 2, '超时 reject 后必须清掉 dbPromise，回写时重新 open')
    assert.deepEqual((await getCachedChapters(sourceId, bookUrl, tocUrl))?.chapters, cloudChapters)
  } finally {
    fetchState.restore()
  }
})

test('local-first cache - versionchange closes connection and clears dbPromise', async () => {
  const mock = await setupTestDb()
  const sourceId = uniqueId('src')
  const bookUrl = uniqueId('book')
  await putCachedChapters(sourceId, bookUrl, tocA)
  assert.equal(mock.openCalls, 1)
  const db = mock.openedDbs[0]
  assert.equal(typeof db.onversionchange, 'function', 'openDb 必须安装 onversionchange')
  db.onversionchange?.({ target: db })
  assert.equal(db.closed, 1, 'versionchange 应主动 close 旧连接')

  const cached = await getCachedChapters(sourceId, bookUrl)
  assert.deepEqual(cached?.chapters, tocA)
  assert.equal(mock.openCalls, 2, 'versionchange 后下一次访问应重建连接')
})

test('local-first cache - main and ReaderScreen share canonical TOC key and refresh force paths', () => {
  const main = readFileSync(new URL('../src/main.tsx', import.meta.url), 'utf8')
  const reader = readFileSync(new URL('../src/ReaderScreen.tsx', import.meta.url), 'utf8')
  assert.ok(main.includes('api.chapters(safeDetails.sourceId, item.bookUrl, undefined, { tocUrl: safeDetails.tocUrl })'), '书架开书必须同时携带 bookUrl 与 tocUrl')
  assert.ok(reader.includes('api.chapters(sourceId, bookUrl, undefined, { tocUrl: currentBook.details.tocUrl })'), '阅读器目录校验必须使用同一 canonical key')
  assert.ok(reader.includes('api.refreshChapters(sourceId, bookUrl, currentBook.details.tocUrl)'), '阅读器强刷必须使用同一 canonical key')
  assert.ok(reader.includes('const unsubscribe = subscribeTocRefreshed'), 'ReaderScreen 必须订阅后台目录更新')
  assert.ok(reader.includes('return unsubscribe'), 'ReaderScreen 卸载时必须取消订阅')
  assert.ok(reader.includes('api.content(currentBook.details.sourceId, chapter.url, currentBook.bookUrl, { forceRefresh: true })'), '替换净化规则变更重载正文必须强刷绕过缓存')
})

test('local-first cache - SW no longer has dead /api/book/toc rule and keeps reader POST APIs out of cache', () => {
  const vite = readFileSync(new URL('../vite.config.ts', import.meta.url), 'utf8')
  assert.equal(vite.includes('/api/book/toc'), false, '已失效的 /api/book/toc 规则必须删除')
  assert.ok(vite.includes("url.pathname === '/api/books/chapters'"), 'SW 需显式识别真实目录 POST 路径')
  assert.ok(vite.includes("url.pathname === '/api/books/content'"), 'SW 需显式识别真实正文 POST 路径')
  assert.ok(vite.includes("method: 'POST'"), 'POST 阅读接口规则必须限定 HTTP 方法')
  assert.ok(vite.includes("handler: 'NetworkOnly'"), 'POST 阅读接口不得被 Service Worker 缓存')
  assert.ok(vite.includes('legado-covers') && vite.includes('legado-fonts') && vite.includes('legado-manga') && vite.includes('legado-audio'), '静态资源/封面/字体/图片/音频缓存不得被破坏')
})
