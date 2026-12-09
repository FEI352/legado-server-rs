import test from 'node:test'
import assert from 'node:assert/strict'
import { displayChapterTitle } from '../src/searchFilters'

test('displayChapterTitle - 去掉起点免费章的 💮〖〗 装饰与填充空格', () => {
  assert.equal(
    displayChapterTitle('\u{1F4AE}〖第一章 你们这游戏挺逼真啊         〗\u{1F4AE}'),
    '第一章 你们这游戏挺逼真啊',
  )
  assert.equal(displayChapterTitle('\u{1F4AE}〖欢迎收藏〗\u{1F4AE}'), '欢迎收藏')
})

test('displayChapterTitle - VIP 章保留 💎 锁定标记但去掉包装层', () => {
  assert.equal(
    displayChapterTitle('\u{1F48E}〖第一百三十章 贝克兰德的隐秘聚会（第一更）                                      〗\u{1F48E}'),
    '\u{1F48E}第一百三十章 贝克兰德的隐秘聚会（第一更）',
  )
})

test('displayChapterTitle - 普通标题原样通过，空值安全', () => {
  assert.equal(displayChapterTitle('第一章 绯红'), '第一章 绯红')
  assert.equal(displayChapterTitle(''), '')
  assert.equal(displayChapterTitle(null), '')
  assert.equal(displayChapterTitle(undefined), '')
})
