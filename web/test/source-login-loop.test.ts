import test from 'node:test'
import assert from 'node:assert/strict'

test('SourceLoginModal - parent refresh with a new source object does not loop login-ui/login-check', async () => {
  const { JSDOM } = await import('jsdom')
  const dom = new JSDOM('<!doctype html><html><body></body></html>', {
    url: 'https://read.ching.icu/#sources',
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
  const originalFetch = globalThis.fetch
  let uiCalls = 0
  let checkCalls = 0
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

    globalThis.fetch = async (input: RequestInfo | URL): Promise<Response> => {
      const url = input.toString()
      if (url.includes('/login-ui')) {
        uiCalls += 1
        return new Response(JSON.stringify({
          sourceId: 'https://www.qidian.com',
          sourceName: '起点中文',
          hasLogin: true,
          loginUi: [{ name: '用户名', type: 'text' }],
          loginInfo: {},
          loginHeader: null,
          sourceVariable: null,
          loggedIn: true,
          loginUpdatedAt: 1,
          cookieCount: 59,
          loginExpired: false,
        }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/login-check')) {
        checkCalls += 1
        return new Response(JSON.stringify({
          loggedIn: false,
          message: '未登录',
          cookieCount: 59,
          loginExpired: true,
        }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      return new Response('{}', { status: 200, headers: { 'Content-Type': 'application/json' } })
    }

    const React = await import('react')
    const { act } = React
    const { createRoot } = await import('react-dom/client')
    const { SourceLoginModal } = await import('../src/SourceLoginModal')
    const { changeAppLanguage } = await import('../src/i18n')
    await changeAppLanguage('zh-CN')

    let parentRenders = 0
    function Parent() {
      parentRenders += 1
      const [source, setSource] = React.useState({ id: 'https://www.qidian.com', name: '起点中文' })
      return React.createElement(SourceLoginModal, {
        sourceId: source.id,
        sourceName: source.name,
        onClose: () => {},
        onToast: () => {},
        onStatusChanged: () => {
          setSource(prev => ({ ...prev }))
        },
      })
    }

    const container = win.document.createElement('div')
    win.document.body.appendChild(container)
    root = createRoot(container)

    await act(async () => {
      root!.render(React.createElement(Parent))
    })
    await act(async () => {
      await new Promise(resolve => setTimeout(resolve, 150))
    })

    assert.equal(uiCalls, 1, '/login-ui 只应请求 1 次')
    assert.equal(checkCalls, 1, '/login-check 只应请求 1 次')
    assert.ok(parentRenders >= 2, '父组件应因刷新回调以新 source 对象重渲染')

    const form = container.querySelector('.source-login-flex-form')
    assert.ok(form, '可视化登录表单应渲染')
    const pasteButton = Array.from(form!.querySelectorAll('button')).find(btn =>
      (btn.textContent || '').includes('粘贴 Cookie / Token'),
    )
    assert.ok(pasteButton, '粘贴 Cookie / Token 入口应位于主操作区')

    await act(async () => {
      await new Promise(resolve => setTimeout(resolve, 250))
    })
    assert.equal(uiCalls, 1, '父组件重渲染后 /login-ui 不应再次请求')
    assert.equal(checkCalls, 1, '父组件重渲染后 /login-check 不应再次请求')
  } finally {
    try {
      if (root) {
        const React = await import('react')
        await React.act(async () => { root!.unmount() })
      }
    } catch {}
    globalThis.fetch = originalFetch
    for (const [key, descriptor] of saved) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor)
      else delete (globalThis as Record<string, unknown>)[key]
    }
    dom.window.close()
  }
})
