import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

/**
 * 冷启动默认页必须是「书架」，不是「书库」。
 *
 * 历史 bug：pageFromHash 对空 hash / 未知 hash 回退到 'library'，
 * 而 PWA 的 start_url 与「我的书架」快捷方式都指向 '/'，
 * 于是打开 read.ching.icu 直接落到书库页；同时 '#library' 没有
 * 显式分支，点「书库」标签后 location.hash='#library' 一刷新
 * 就被回退逻辑吞掉。锁定三件事防回归：
 *  1. 无 hash 回退 = 'shelf'；
 *  2. '#library' 有显式分支（书库页刷新后仍可达）；
 *  3. 旧 PWA 快捷方式残留的 '#replace-rules' 别名仍能进规则页。
 */
const main = readFileSync(new URL('../src/main.tsx', import.meta.url), 'utf8')
const viteConfig = readFileSync(new URL('../vite.config.ts', import.meta.url), 'utf8')

test('default page - pageFromHash falls back to shelf, not library', () => {
  const line = main.split('\n').find(l => l.includes('const pageFromHash')) ?? ''
  assert.ok(line, '必须能定位到 pageFromHash 定义')
  assert.ok(line.endsWith(`: 'shelf'`), `无 hash / 未知 hash 应回退到书架，实际行尾：${line.slice(-40)}`)
  assert.equal(line.includes(`: 'library'`), false, '回退分支不得再指向书库')
})

test('default page - #library has an explicit branch so the library tab survives refresh', () => {
  assert.ok(
    main.includes(`location.hash === '#library' ? 'library'`),
    "navigate('library') 设的 #library 必须有显式解析分支，否则刷新即被默认页吞掉",
  )
})

test('default page - legacy #replace-rules shortcut alias still resolves to rules page', () => {
  assert.ok(main.includes(`location.hash === '#replace-rules'`), '旧 PWA 快捷方式的 #replace-rules 必须保留别名解析')
})

test('default page - PWA shortcuts point at canonical hashes', () => {
  assert.ok(viteConfig.includes("url: '/#shelf'"), '「我的书架」快捷方式应显式指向 /#shelf')
  assert.ok(viteConfig.includes("url: '/#rules'"), '「替换净化」快捷方式应指向规范的 /#rules')
  assert.equal(viteConfig.includes("url: '/#replace-rules'"), false, 'manifest 里不得再写无解析分支的 #replace-rules')
})
