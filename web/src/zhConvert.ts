import { Converter as T2CNConverter } from 'opencc-js/t2cn'
import { Converter as CN2TConverter } from 'opencc-js/cn2t'
import type { ReaderScriptConvertMode } from './readerSettings'

let cachedT2S: ((text: string) => string) | null = null
let cachedS2T: ((text: string) => string) | null = null

export function getT2SConverter(): (text: string) => string {
  if (!cachedT2S) cachedT2S = T2CNConverter({ from: 't', to: 'cn' })
  return cachedT2S
}

export function getS2TConverter(): (text: string) => string {
  if (!cachedS2T) cachedS2T = CN2TConverter({ from: 'cn', to: 't' })
  return cachedS2T
}

export function convertScript(text: string, mode: ReaderScriptConvertMode | undefined): string {
  if (!text || !mode || mode === 'off') return text
  try {
    return mode === 't2s' ? getT2SConverter()(text) : getS2TConverter()(text)
  } catch {
    return text
  }
}

// Convert only text segments, leaving <img ...> tags untouched so illustration
// proxy URLs (upstream src/alt) are never rewritten.
const IMG_TAG_RE = /<img\b[^>]*>/gi

export function convertParagraphText(line: string, mode: ReaderScriptConvertMode | undefined): string {
  if (!line || !mode || mode === 'off') return line
  if (!/[\u3400-\u9fff]/.test(line)) return line
  IMG_TAG_RE.lastIndex = 0
  let out = ''
  let cursor = 0
  let m: RegExpExecArray | null
  let found = false
  while ((m = IMG_TAG_RE.exec(line)) !== null) {
    found = true
    out += convertScript(line.slice(cursor, m.index), mode) + m[0]
    cursor = m.index + m[0].length
  }
  if (!found) return convertScript(line, mode)
  out += convertScript(line.slice(cursor), mode)
  return out
}
