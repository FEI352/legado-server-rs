import type { ReaderTheme } from './readerSettings'

export const PWA_THEME_COLORS: Record<ReaderTheme, string> = {
  dark: '#292e2b',
  paper: '#f8fbf2',
  light: '#ffffff',
}

export function syncPwaThemeColor(theme: ReaderTheme): void {
  if (typeof document === 'undefined') return
  const color = PWA_THEME_COLORS[theme] ?? PWA_THEME_COLORS.light
  const isDark = theme === 'dark'
  const colorScheme = isDark ? 'dark' : 'light'
  document.documentElement.style.colorScheme = colorScheme
  const colorSchemeMeta = document.querySelector<HTMLMetaElement>('meta[name="color-scheme"]')
  if (colorSchemeMeta) {
    colorSchemeMeta.content = colorScheme
  }
  const metas = document.querySelectorAll<HTMLMetaElement>('meta[name="theme-color"]')
  if (metas.length === 0) {
    const meta = document.createElement('meta')
    meta.name = 'theme-color'
    meta.content = color
    document.head.appendChild(meta)
  } else {
    metas.forEach((meta, idx) => {
      if (idx === 0) {
        meta.removeAttribute('media')
        meta.content = color
      } else {
        meta.remove()
      }
    })
  }
  const appleBar = document.querySelector<HTMLMetaElement>('meta[name="apple-mobile-web-app-status-bar-style"]')
  if (appleBar) {
    appleBar.content = isDark ? 'black-translucent' : 'default'
  }
}
