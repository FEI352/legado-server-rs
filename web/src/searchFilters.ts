import { SearchResult } from './api'

export type SortMode = 'smart' | 'sources' | 'exact' | 'name'

export type SearchGroup = {
  key: string
  name: string
  author?: string
  sources: SearchResult[]
}

export type SearchFilters = {
  query: string
  minimumSources: 1 | 2 | 3
  withIntro: boolean
  withCover: boolean
  sortMode: SortMode
}

export const defaultSearchFilters: SearchFilters = {
  query: '',
  minimumSources: 1,
  withIntro: false,
  withCover: false,
  sortMode: 'smart',
}

/**
 * 阅读场景下展示章节标题时，去掉书源规则硬塞进目录标题的装饰。
 * 起点源的 ruleToc 会把免费章包装成 `💮〖<标题><填充空格>〗💮`、VIP 章换成 `💎`，
 * 直接当正文标题渲染会满屏花朵和空格。只剥装饰层，保留 💎 前缀标示 VIP 锁定章节。
 */
export function displayChapterTitle(raw: string | null | undefined): string {
  if (!raw) return ''
  let t = raw.trim()
  const isVip = /^\u{1F48E}/u.test(t)
  const wrapped = t.match(/^(?:[\u{1F4AE}\u{1F48E}\u{1F3EE}]\s*)?[\u3016\u3010\u300E\u300C](.*)[\u3017\u3011\u300F\u300D]\s*(?:[\u{1F4AE}\u{1F48E}\u{1F3EE}]\s*)?$/su)
  if (wrapped) t = wrapped[1]
  t = t.replace(/^[\u{1F4AE}\u{1F48E}\u{1F3EE}\s]+|[\u{1F4AE}\u{1F48E}\u{1F3EE}\s]+$/gu, '')
  t = t.trim().replace(/\s{2,}/g, ' ')
  return isVip && t ? `\u{1F48E}${t}` : t
}

export function cleanTitle(raw: string): string {
  if (!raw) return ''
  let cleaned = raw.trim()

  // 1. Remove leading category tags if there is remaining title, e.g. 【都市】重生之大玩家 -> 重生之大玩家
  cleaned = cleaned.replace(/^(\[[^\]]{1,10}\]|【[^】]{1,10}】|《[^》]{1,10}》|（[^）]{1,10}）|\([^)\s]{1,10}\)|「[^」]{1,10}」|『[^』]{1,10}』)(?=\S)/u, (match) => {
    const rest = cleaned.slice(match.length).trim()
    return rest.length >= 2 ? '' : match
  }).trim()

  // 2. Strip surrounding punctuation and brackets
  cleaned = cleaned.replace(/^[\s\p{P}\[\]【】《》""''“”‘’（）()「」『』〈〉]+/gu, '')
                   .replace(/[\s\p{P}\[\]【】《》""''“”‘’（）()「」『』〈〉]+$/gu, '')
                   .trim()

  return cleaned || raw.trim()
}

export function cleanAuthor(raw?: string): string | undefined {
  if (!raw) return undefined
  let cleaned = raw.trim()
  cleaned = cleaned.replace(/^[\s\p{P}\[\]【】《》""''“”‘’（）()「」『』〈〉]+/gu, '')
                   .replace(/[\s\p{P}\[\]【】《》""''“”‘’（）()「」『』〈〉]+$/gu, '')
                   .trim()
  if (!cleaned || cleaned === '未知' || cleaned === '未知作者' || cleaned === 'null' || cleaned === 'undefined') {
    return undefined
  }
  return cleaned
}

export function calculateRelevanceScore(group: SearchGroup, keyword: string): number {
  const q = cleanTitle(keyword).trim().toLowerCase()
  if (!q) {
    return (group.sources.length * 10) +
      (group.sources.some(s => Boolean(s.coverUrl)) ? 5 : 0) +
      (group.sources.some(s => Boolean(s.intro?.trim())) ? 5 : 0)
  }

  const title = cleanTitle(group.name).toLowerCase()
  const author = (cleanAuthor(group.author) || '').toLowerCase()

  let score = 0

  // 1. Title matching bonuses
  if (title === q) {
    score += 1200
  } else if (title.startsWith(q)) {
    score += 600
  } else if (title.includes(q)) {
    score += 300
  } else if (q.includes(title) && title.length >= 2) {
    score += 200
  } else {
    let matchedChars = 0
    for (const char of q) {
      if (title.includes(char)) matchedChars++
    }
    const ratio = matchedChars / Math.max(q.length, 1)
    if (ratio >= 0.5) {
      score += Math.round(ratio * 150)
    }
  }

  // 2. Author matching bonuses
  if (author) {
    if (author === q) {
      score += 500
    } else if (author.includes(q)) {
      score += 250
    } else if (q.includes(author) && author.length >= 2) {
      score += 200
    }
  }

  // 3. Multi-source popularity bonus
  const sourceCount = group.sources.length
  score += Math.min(sourceCount, 50) * 15
  if (sourceCount >= 3) score += 50
  if (sourceCount >= 5) score += 50

  // 4. Metadata richness bonus
  if (group.sources.some(s => Boolean(s.intro?.trim()))) score += 20
  if (group.sources.some(s => Boolean(s.coverUrl))) score += 20
  if (group.author && cleanAuthor(group.author)) score += 30

  // 5. Title length noise penalty for non-exact matches
  if (title !== q && title.length > q.length) {
    score -= Math.min(60, (title.length - q.length) * 2)
  }

  return score
}

export function sortSearchGroups(groups: SearchGroup[], sortMode: SortMode, keyword: string): SearchGroup[] {
  const result = [...groups]
  switch (sortMode) {
    case 'smart': {
      const scoreCache = new Map<string, number>()
      const getScore = (g: SearchGroup) => {
        let sc = scoreCache.get(g.key)
        if (sc === undefined) {
          sc = calculateRelevanceScore(g, keyword)
          scoreCache.set(g.key, sc)
        }
        return sc
      }
      return result.sort((a, b) => {
        const diff = getScore(b) - getScore(a)
        if (diff !== 0) return diff
        if (b.sources.length !== a.sources.length) return b.sources.length - a.sources.length
        return a.name.localeCompare(b.name, 'zh-Hans-CN')
      })
    }
    case 'sources':
      return result.sort((a, b) => {
        if (b.sources.length !== a.sources.length) return b.sources.length - a.sources.length
        return calculateRelevanceScore(b, keyword) - calculateRelevanceScore(a, keyword)
      })
    case 'exact': {
      const q = cleanTitle(keyword).trim().toLowerCase()
      const getExactRank = (g: SearchGroup) => {
        const t = cleanTitle(g.name).toLowerCase()
        if (t === q) return 0
        if (t.startsWith(q)) return 1
        if (t.includes(q)) return 2 + Math.min(50, t.length - q.length)
        return 100 + Math.min(50, t.length - q.length)
      }
      return result.sort((a, b) => {
        const rankA = getExactRank(a)
        const rankB = getExactRank(b)
        if (rankA !== rankB) return rankA - rankB
        return b.sources.length - a.sources.length
      })
    }
    case 'name':
      return result.sort((a, b) => cleanTitle(a.name).localeCompare(cleanTitle(b.name), 'zh-Hans-CN'))
    default:
      return result
  }
}

export function filterSearchGroups(groups: SearchGroup[], filters: SearchFilters, keyword: string = ''): SearchGroup[] {
  const query = filters.query.trim().toLocaleLowerCase()
  const filtered = groups.filter(group => {
    const searchable = `${group.name} ${group.author ?? ''}`.toLocaleLowerCase()
    return (!query || searchable.includes(query))
      && group.sources.length >= filters.minimumSources
      && (!filters.withIntro || group.sources.some(source => Boolean(source.intro?.trim())))
      && (!filters.withCover || group.sources.some(source => Boolean(source.coverUrl)))
  })
  return sortSearchGroups(filtered, filters.sortMode, keyword)
}

export function isExactMatch(group: SearchGroup, keyword: string): boolean {
  const q = cleanTitle(keyword).trim().toLowerCase()
  if (!q) return false
  const t = cleanTitle(group.name).toLowerCase()
  return t === q
}

export function isPopularMatch(group: SearchGroup): boolean {
  return group.sources.length >= 3
}

