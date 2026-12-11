import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

/**
 * 两个线上回归的源码契约（2026-12-11 用户实测录屏）：
 *
 * 1) 双栏失效：measurePagination 的两遍测量（pass1 改宽 → rAF → pass2 量页数）若没有
 *    代次令牌，设置切换（栏模式 / 版心宽度）后旧闭包的 rAF 链与新实例反复互抢
 *    columnWidthRef，帧内最后写入者赢——旧单栏状态能把新双栏盖回去，表现为
 *    「设置里选了双栏、渲染却是整幅单栏」。锁定三件事：
 *    ① 代次守卫存在且在 rAF 回调入口先行退出；
 *    ② fonts.ready / ResizeObserver 走最新引用，而不是注册时的旧闭包。
 *
 * 2) 已缓存章节点击仍转圈：服务端已缓存正文时，开书路径必须在开阅读器前
 *    预取恢复章正文并播种进预加载缓存（ReaderScreen 按 URL 命中同步路径，
 *    不再「清空正文 → 骨架屏 → 回源」）；且预取字段不得进 sessionStorage。
 */
const reader = readFileSync(new URL('../src/ReaderScreen.tsx', import.meta.url), 'utf8')
const main = readFileSync(new URL('../src/main.tsx', import.meta.url), 'utf8')
const css = readFileSync(new URL('../src/styles.css', import.meta.url), 'utf8')

test('measure race - stale rAF chains abort via generation token', () => {
  assert.ok(reader.includes('const measureGenRef = useRef(0)'), '必须有测量代次令牌')
  assert.ok(reader.includes('const gen = ++measureGenRef.current'), '每次测量必须领取新代次')
  assert.ok(
    reader.includes('if (gen !== measureGenRef.current) return'),
    'rAF 回调入口必须先验代次，过期链直接退出、不碰状态',
  )
})

test('measure race - fonts/ResizeObserver go through the latest measurePagination ref', () => {
  assert.ok(reader.includes('const measurePaginationRef = useRef(measurePagination)'), '必须持有最新测量引用')
  assert.ok(reader.includes('measurePaginationRef.current = measurePagination'), '每次渲染必须刷新最新引用')
  assert.ok(reader.includes('if (!fontsCancelled) measurePaginationRef.current()'), 'fonts.ready 必须走最新引用')
  assert.ok(reader.includes('new ResizeObserver(() => measurePaginationRef.current())'), 'ResizeObserver 必须走最新引用')
})

test('instant open - shelf open prefetches resume-chapter content in parallel with progress merge', () => {
  assert.ok(main.includes('api.content(safeDetails.sourceId, chapters[clampedPre].url, item.bookUrl)'), '开书路径必须预取将打开章节的正文')
  assert.ok(main.includes('prefetchedContent,'), '预取结果必须透传给 openReader')
  assert.ok(main.includes('const [mergedPart, prefetchedContent] = await Promise.all(['), '合并进度与正文预取必须并发，不得串行等待')
})

test('instant open - ReaderScreen seeds preload cache from prefetchedContent and caches applied chapters', () => {
  assert.ok(reader.includes('prefetchedContent?: { url: string; content: string }'), 'OpenBook 必须能携带预取正文')
  assert.ok(reader.includes('openBook.prefetchedContent'), 'ReaderScreen 必须把预取正文播种进预加载缓存')
  assert.ok(reader.includes('preloadedContentRef.current.set(chapter.url, nextContent)'), 'applyContent 必须把已装载正文回填预加载缓存')
  assert.ok(reader.includes("if (settings.pageMode === 'paginate') preloadNextChapter(chapter.index)"), '分页模式装载后必须顺手预取下一章')
})

test('deferred skeleton - green loading badge only appears after a delay, fast cached loads never flash it', () => {
  assert.ok(reader.includes('setTimeout(() => setShowLoadingSkeleton(true), 350)'), '骨架必须延迟 350ms 才出现')
  assert.ok(reader.includes('{loading && showLoadingSkeleton && <ReaderContentSkeleton />}'), '分页模式骨架必须以延迟标志门控')
  assert.ok(reader.includes('entry.isCurrent && loading && showLoadingSkeleton'), '滚动模式当前章骨架必须以延迟标志门控')
})

test('chapter load - main path reuses the deduped loadChapterText channel instead of a second request', () => {
  assert.ok(reader.includes('loadChapterText(pos)'), '主章加载必须走去重通道（预取在途时等同一 Promise）')
  assert.ok(reader.includes('currentBook.chapters.findIndex(c => c.url === chapter.url)'), '章节序位必须以 URL 解析，不能假设 index 等于数组下标')
})

test('chapter turn - frozen snapshot covers the blank frame and slides out against the incoming page', () => {
  assert.ok(reader.includes('const [turnSnapshot, setTurnSnapshot]'), '翻章必须持有旧页冻结快照状态')
  assert.ok(reader.includes('paragraphs: [...paragraphs]'), '快照必须在翻章起点复制当前段落（清空后不可恢复）')
  assert.ok(reader.includes('translateX: pageIndex * stride'), '快照必须记录轨道偏移，冻结层才能还原当前页')
  assert.ok(reader.includes('reader-turn-frozen${chapterTurn === \'in\''), '冻结层必须只在转场期间渲染并按阶段选离场方向')
  assert.ok(reader.includes('turnSnapshot.paragraphs.map'), '冻结层必须按快照段落渲染旧页')
  assert.ok(css.includes('.reader-turn-frozen { position: absolute; inset: 0;'), '冻结层样式必须存在且盖满视口')
  assert.ok(css.includes('@keyframes reader-turn-out-next'), '旧页向左滑出关键帧必须存在')
  assert.ok(css.includes('@keyframes reader-turn-out-prev'), '旧页向右滑出关键帧必须存在')
  assert.ok(css.includes('.reader-turn-frozen.is-out-next,'), 'reduced-motion 1ms 豁免必须覆盖冻结层（否则离场动画事件不派发、快照永不弃）')
})

test('chapter turn - failed load drops the frozen layer so the error is not hidden behind the old page', () => {
  const catchBlock = reader.split("setMessage(error instanceof Error ? error.message : t('reader.cannotReadContent'")[1] ?? ''
  assert.ok(catchBlock.includes('setTurnSnapshot(null)'), '加载失败必须立刻撤冻结层')
  assert.ok(catchBlock.includes('setChapterTurn(null)'), '加载失败必须立刻撤转场态')
})

test('instant open - prefetched content never reaches sessionStorage', () => {
  assert.ok(main.includes('const sessionBook: OpenBook = {'), 'sessionStorage 必须用剥离预取字段的 sessionBook')
  assert.equal(main.includes('sessionStorage.setItem(readerStorageKey, JSON.stringify({ book, index }))'), false, '不得再把含预取正文的 book 直接写进 sessionStorage')
})
