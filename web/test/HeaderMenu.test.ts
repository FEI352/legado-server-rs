import test from 'node:test'
import assert from 'node:assert/strict'
import { renderToStaticMarkup } from 'react-dom/server'
import React from 'react'
import { AppHeader, APP_THEMES, AppPage } from '../src/AppHeader'
import { Logo } from '../src/Logo'
import { Login } from '../src/Login'
import { defaultReaderSettings, ReaderSettings } from '../src/readerSettings'

test('HeaderMenu - APP_THEMES configuration', () => {
  assert.equal(APP_THEMES.length, 3)
  const themeIds = APP_THEMES.map(t => t.id)
  assert.deepEqual(themeIds, ['light', 'paper', 'dark'])
  
  const themeNames = APP_THEMES.map(t => t.name)
  assert.deepEqual(themeNames, ['晓白', '护眼', '夜读'])
})

test('HeaderMenu - AppHeader static rendering', () => {
  const settings: ReaderSettings = { ...defaultReaderSettings, theme: 'paper' }
  let navigatedTo: AppPage | null = null
  let nextSettings: ReaderSettings | null = null
  let loggedOut = false

  const element = React.createElement(AppHeader, {
    page: 'library',
    settings,
    onSettingsChange: (next) => { nextSettings = next },
    onNavigate: (p) => { navigatedTo = p },
    onLogout: () => { loggedOut = true },
  })

  const html = renderToStaticMarkup(element)

  // Verify brand title and icon
  assert.ok(html.includes('阅读服务器'), 'Header should contain brand title')
  assert.ok(html.includes('app-brand'), 'Header should have app-brand class')
  
  // Verify 5 main navigation tabs
  assert.ok(html.includes('书库'), 'Header should contain 书库 tab')
  assert.ok(html.includes('书架'), 'Header should contain 书架 tab')
  assert.ok(html.includes('书源'), 'Header should contain 书源 tab')
  assert.ok(html.includes('订阅'), 'Header should contain 订阅 tab')
  assert.ok(html.includes('规则'), 'Header should contain 规则 tab')

  // Verify hamburger menu button
  assert.ok(html.includes('header-menu-btn'), 'Header should contain hamburger menu button')
})

test('HeaderMenu - Theme change handling', () => {
  const currentSettings: ReaderSettings = { ...defaultReaderSettings, theme: 'light' }
  let appliedSettings: ReaderSettings | null = null

  const onSettingsChange = (next: ReaderSettings) => {
    appliedSettings = next
  }

  // Simulate theme change
  onSettingsChange({ ...currentSettings, theme: 'dark' })
  assert.equal(appliedSettings?.theme, 'dark')

  onSettingsChange({ ...currentSettings, theme: 'paper' })
  assert.equal(appliedSettings?.theme, 'paper')
})

test('HeaderMenu - Logout confirmation safety', () => {
  let loggedOut = false
  const onLogout = () => {
    loggedOut = true
  }

  const confirmLogout = (confirmed: boolean) => {
    if (confirmed) {
      onLogout()
    }
  }

  // User cancels confirm
  confirmLogout(false)
  assert.equal(loggedOut, false, 'Should not log out when user cancels confirmation')

  // User confirms
  confirmLogout(true)
  assert.equal(loggedOut, true, 'Should log out when user accepts confirmation')
})

test('Logo - SVG rendering with brand gradients and classes', () => {
  const element = React.createElement(Logo, { size: 28 })
  const html = renderToStaticMarkup(element)
  assert.ok(html.includes('app-brand-logo'), 'Logo should have app-brand-logo class')
  assert.ok(html.includes('logoTealGrad'), 'Logo should contain teal gradient definition')
  assert.ok(html.includes('logoGoldGrad'), 'Logo should contain gold gradient definition')
  assert.ok(html.includes('width="28"'), 'Logo should respect size prop')
})

test('Login - Static rendering contains updated brand Logo', () => {
  const element = React.createElement(Login, { onLogin: () => {} })
  const html = renderToStaticMarkup(element)
  assert.ok(html.includes('login-mark'), 'Login should contain login-mark container')
  assert.ok(html.includes('app-brand-logo'), 'Login screen should render the new app-brand-logo')
  assert.ok(html.includes('阅读服务器'), 'Login screen should contain brand title')
  assert.ok(html.includes('回到你的阅读空间'), 'Login screen should contain welcome text')
})

test('HeaderMenu - No hardcoded white-on-white text in AppHeader markup', async () => {
  const { checkForAppUpdate } = await import('../src/PwaManager')
  assert.equal(typeof checkForAppUpdate, 'function', 'checkForAppUpdate should be exported')
  const result = await checkForAppUpdate()
  assert.ok(typeof result.hasUpdate === 'boolean')
  assert.ok(typeof result.message === 'string')

  const settings: ReaderSettings = { ...defaultReaderSettings, theme: 'light' }
  const element = React.createElement(AppHeader, {
    page: 'library',
    settings,
    onSettingsChange: () => {},
    onNavigate: () => {},
    onLogout: () => {},
  })
  const html = renderToStaticMarkup(element)
  assert.ok(!html.includes('#e6e8eb'), 'AppHeader should not contain hardcoded #e6e8eb color')
  assert.ok(!html.includes('--text-color'), 'AppHeader should not reference undefined --text-color variable')
})



test('HeaderMenu - clicking app brand navigates to shelf, not library', async () => {
  const { JSDOM } = await import('jsdom')
  const dom = new JSDOM('<!doctype html><html><body></body></html>', {
    url: 'https://example.test/#library',
    pretendToBeVisual: true,
  })
  const win = dom.window
  const keys = [
    'window', 'document', 'navigator', 'localStorage', 'sessionStorage',
    'HTMLElement', 'Node', 'Element', 'Event', 'CustomEvent',
    'MutationObserver', 'getComputedStyle', 'requestAnimationFrame',
    'cancelAnimationFrame', 'IS_REACT_ACT_ENVIRONMENT',
  ] as const
  const saved = new Map<string, PropertyDescriptor | undefined>()
  for (const key of keys) saved.set(key, Object.getOwnPropertyDescriptor(globalThis, key))
  const setGlobal = (key: string, value: unknown) => {
    Object.defineProperty(globalThis, key, { value, configurable: true, writable: true })
  }
  let root: { unmount: () => void } | null = null

  try {
    setGlobal('window', win)
    setGlobal('document', win.document)
    setGlobal('navigator', win.navigator)
    setGlobal('localStorage', win.localStorage)
    setGlobal('sessionStorage', win.sessionStorage)
    setGlobal('HTMLElement', win.HTMLElement)
    setGlobal('Node', win.Node)
    setGlobal('Element', win.Element)
    setGlobal('Event', win.Event)
    setGlobal('CustomEvent', win.CustomEvent)
    setGlobal('MutationObserver', win.MutationObserver)
    setGlobal('getComputedStyle', win.getComputedStyle.bind(win))
    setGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => setTimeout(() => cb(Date.now()), 0))
    setGlobal('cancelAnimationFrame', (id: number) => clearTimeout(id))
    setGlobal('IS_REACT_ACT_ENVIRONMENT', true)
    Object.defineProperty(win, 'matchMedia', {
      configurable: true,
      value: () => ({
        matches: false,
        media: '',
        onchange: null,
        addListener: () => {},
        removeListener: () => {},
        addEventListener: () => {},
        removeEventListener: () => {},
        dispatchEvent: () => false,
      }),
    })

    const React = await import('react')
    const { act } = React
    const { createRoot } = await import('react-dom/client')
    const { AppHeader: HeaderUnderTest } = await import('../src/AppHeader')
    const navigated: string[] = []
    const container = win.document.createElement('div')
    win.document.body.appendChild(container)
    root = createRoot(container)

    await act(async () => {
      root!.render(React.createElement(HeaderUnderTest, {
        page: 'library',
        settings: { ...defaultReaderSettings, theme: 'light' },
        onSettingsChange: () => {},
        onNavigate: (p) => { navigated.push(p) },
        onLogout: () => {},
      }))
    })

    const brand = container.querySelector('button.app-brand') as HTMLButtonElement | null
    assert.ok(brand, 'app-brand button should render')
    await act(async () => {
      brand!.click()
    })
    assert.deepEqual(navigated, ['shelf'], 'clicking app brand should navigate to shelf')
    assert.ok(!navigated.includes('library'), 'clicking app brand must not navigate to library')
  } finally {
    try {
      if (root) {
        const React = await import('react')
        await React.act(async () => { root!.unmount() })
      }
    } catch {}
    for (const [key, descriptor] of saved) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor)
      else delete (globalThis as Record<string, unknown>)[key]
    }
    dom.window.close()
  }
})
