import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { api } from '../src/api'
import {
  putOfflineChapter,
  getOfflineChapter,
  putCachedChapters,
  getCachedChapters,
} from '../src/offlineStorage'

/**
 * 本地优先阅读缓存回归测试。
 *
 * 优先复用 run-all 中 offline-pwa.test.ts 已安装的 IndexedDB mock；单文件运行时补一个最小 mock。
 */
function ensureIndexedDB() {
  if (typeof (globalThis as any).indexedDB !== 'undefined') return

  class MockRequest {
    result: any = null
    error: any = null
    onsuccess: ((e: any) => void) | null = null
    onerror: ((e: any) => void) | null = null
  }

  class MockStore {
    data = new Map<string, any>()
    name: string
    constructor(name: string) {
      this.name = name
    }
    put(value: any) {
      const key = String(value?.key)
      this.data.set(key, value)
      const req = new MockRequest()
      req.result = key
      setTimeout(() => req.onsuccess?.({ target: req }), 0)
      return req
    }
    get(key: any) {
      const req = new MockRequest()
      req.result = this.data.get(String(key))
      setTimeout(() => req.onsuccess?.({ target: req }), 0)
      return req
    }
    delete(key: any) {
      this.data.delete(String(key))
      const req = new MockRequest()
      setTimeout(() => req.onsuccess?.({ target: req }), 0)
      return req
    }
    clear() {
      this.data.clear()
      const req = new MockRequest()
      setTimeout(() => req.onsuccess?.({ target: req }), 0)
      return req
    }
  }

  class MockDatabase {
    stores = new Map<string, MockStore>()
    objectStoreNames = {
      contains: (name: string) => this.stores.has(name),
    }
    createObjectStore(name: string) {
      const store = new MockStore(name)
      this.stores.set(name, store)
      return store
    }
    transaction(name: string) {
      let store = this.stores.get(name)
      if (!store) {
        store = new MockStore(name)
        this.stores.set(name, store)
      }
      return { objectStore: () => store }
    }
  }

  const db = new MockDatabase()
  db.createObjectStore('chapters')
  db.createObjectStore('tocs')
  ;(globalThis as any).indexedDB = {
    open: () => {
      const req = new MockRequest()
      req.result = db
      setTimeout(() => req.onsuccess?.({ target: req }), 0)
      return req
    },
  }
  ;(globalThis as any).IDBKeyRange = { only: (value: any) => value }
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

test('local-first content - IndexedDB hit skips network', async () => {
  ensureIndexedDB()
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
  ensureIndexedDB()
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
  ensureIndexedDB()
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
  ensureIndexedDB()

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

test('local-first toc - fresh IndexedDB hit skips network', async () => {
  ensureIndexedDB()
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
  ensureIndexedDB()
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
  ensureIndexedDB()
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

test('local-first toc - explicit refresh bypasses local cache and overwrites it', async () => {
  ensureIndexedDB()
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

test('local-first cache - SW no longer has dead /api/book/toc rule and keeps reader POST APIs out of cache', () => {
  const vite = readFileSync(new URL('../vite.config.ts', import.meta.url), 'utf8')
  assert.equal(vite.includes('/api/book/toc'), false, '已失效的 /api/book/toc 规则必须删除')
  assert.ok(vite.includes("url.pathname === '/api/books/chapters'"), 'SW 需显式识别真实目录 POST 路径')
  assert.ok(vite.includes("url.pathname === '/api/books/content'"), 'SW 需显式识别真实正文 POST 路径')
  assert.ok(vite.includes("method: 'POST'"), 'POST 阅读接口规则必须限定 HTTP 方法')
  assert.ok(vite.includes("handler: 'NetworkOnly'"), 'POST 阅读接口不得被 Service Worker 缓存')
  assert.ok(vite.includes('legado-covers') && vite.includes('legado-fonts') && vite.includes('legado-manga') && vite.includes('legado-audio'), '静态资源/封面/字体/图片/音频缓存不得被破坏')
})
