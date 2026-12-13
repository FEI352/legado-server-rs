import test from 'node:test'
import assert from 'node:assert/strict'
import { convertParagraphText, convertScript } from './zhConvert'

test('zhConvert - off and undefined are identity', () => {
  assert.equal(convertScript('繁體字', 'off'), '繁體字')
  assert.equal(convertScript('繁體字', undefined), '繁體字')
  assert.equal(convertParagraphText('繁體字', 'off'), '繁體字')
})

test('zhConvert - t2s converts sample titles accurately', () => {
  assert.equal(convertScript('0 逃婚文盲不會偶遇變態魔物', 't2s'), '0 逃婚文盲不会偶遇变态魔物')
  assert.equal(convertScript('【變態魔物討伐委託-6銀幣】', 't2s'), '【变态魔物讨伐委托-6银币】')
  assert.equal(convertScript('【地點：赤龍山脈上顎南麓、薄霧森林】', 't2s'), '【地点：赤龙山脉上颚南麓、薄雾森林】')
})

test('zhConvert - s2t round-trips simplified back to traditional', () => {
  assert.equal(convertScript('0 逃婚文盲不会偶遇变态魔物', 's2t'), '0 逃婚文盲不會偶遇變態魔物')
  assert.equal(convertScript('【变态魔物讨伐委托-6银币】', 's2t'), '【變態魔物討伐委託-6銀幣】')
  assert.equal(convertScript('【地点：赤龙山脉上颚南麓、薄雾森林】', 's2t'), '【地點：赤龍山脈上顎南麓、薄霧森林】')
})

test('zhConvert - img tags are left untouched', () => {
  const line = '前文<img src="https://example.com/a.jpg?x=1&y=2" alt="插圖">後文變態'
  const out = convertParagraphText(line, 't2s')
  assert.ok(out.includes('<img src="https://example.com/a.jpg?x=1&y=2" alt="插圖">'), out)
  assert.ok(out.startsWith('前文'), out)
  assert.ok(out.includes('变态'), out)
})
