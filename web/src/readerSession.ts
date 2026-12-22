import type { Chapter } from './api'

export const READER_SESSION_KEY = 'legado-open-book-v1'

/**
 * 阅读器会话快照（仅 sessionStorage，不跨标签页/不落 IndexedDB）。
 *
 * 刷新页面后按此恢复打开的书籍与章节列表；刷新章节列表后必须同步重写，
 * 否则下次整页刷新会从旧快照里恢复出过期的目录。
 */
export function saveReaderSession(book: unknown, index: number): void {
  try {
    sessionStorage.setItem(READER_SESSION_KEY, JSON.stringify({ book, index }))
  } catch {
    // 配额或隐私模式失败不影响阅读
  }
}

export function mergeChapterList(previous: Chapter[], latest: Chapter[]): Chapter[] {
  const byUrl = new Map(previous.map(chapter => [chapter.url, chapter]))
  return latest.map(chapter => byUrl.get(chapter.url) ?? chapter)
}
