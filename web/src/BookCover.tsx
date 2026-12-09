import React, { useEffect, useMemo, useState } from 'react'
import { api } from './api'
import { sanitizeImageUrl } from './sourceImport'

/**
 * 封面地址的**候选链**（按优先级）。
 *
 * 1. `coverKey` ⇒ 本服务的本地副本 `/api/covers/<key>`（无外部依赖、离线可用）；
 * 2. `coverUrl` ⇒ 原始外链（备份导入后补抓失败时唯一可显示的来源）。
 */
export function coverSources(item: { coverKey?: string | null; coverUrl?: string | null }): string[] {
  const sources: string[] = []
  if (item.coverKey) sources.push(api.cover(item.coverKey))
  const external = sanitizeImageUrl(item.coverUrl)
  // 同一个地址只试一次（编辑弹窗曾把 `/api/covers/<自己的 key>` 误存回 coverUrl，会重复请求）
  if (external && !sources.includes(external)) sources.push(external)
  return sources
}

/**
 * 书架/搜索/发现结果的封面图：**按候选链逐个回退（本地副本 → 直连外链 → 服务端缓存代理），全部失败显示文字占位**。
 */
export function BookCover({
  coverKey,
  coverUrl,
  sourceId,
  name,
  fallbackText,
  proxyFallback = true,
  className,
  fallbackClassName,
  referrerPolicy = 'no-referrer',
}: {
  coverKey?: string | null
  coverUrl?: string | null
  sourceId?: string | null
  name: string
  fallbackText?: string
  proxyFallback?: boolean
  /** `<img>` 的 class（与占位 `<span>` 的样式通常不同，故分成两个参数） */
  className?: string
  /** 全部候选都失败时那个文字占位的 class */
  fallbackClassName?: string
  referrerPolicy?: 'no-referrer' | 'origin'
}) {
  const sources = useMemo(() => {
    const base = coverSources({ coverKey, coverUrl })
    if (proxyFallback) {
      const external = sanitizeImageUrl(coverUrl)
      if (external && /^https?:\/\//i.test(external)) {
        const proxyUrl = api.coverProxy(external, sourceId || undefined)
        if (!base.includes(proxyUrl)) base.push(proxyUrl)
      }
    }
    return base
  }, [coverKey, coverUrl, sourceId, proxyFallback])

  const [index, setIndex] = useState(0)
  useEffect(() => {
    setIndex(0)
  }, [coverKey, coverUrl, sourceId])

  if (index >= sources.length) {
    return <span className={fallbackClassName}>{fallbackText ?? name.slice(0, 1)}</span>
  }
  return (
    <img
      className={className}
      src={sources[index]}
      alt=""
      loading="lazy"
      decoding="async"
      referrerPolicy={referrerPolicy}
      onError={() => setIndex(current => current + 1)}
    />
  )
}
