import test from 'node:test';
import assert from 'node:assert/strict';
import {
  MOBILE_TITLE_MAX_CHARS,
  shortenMobileTitle,
} from '../src/components/mobileTitle.ts';

test('短标题原样返回', () => {
  assert.equal(shortenMobileTitle('新对话'), '新对话');
});

test('长标题按字符上限截断并补省略号', () => {
  const title = '对 axon 的 readme 文档和 docs 文档内，比如全景';
  const short = shortenMobileTitle(title);
  assert.equal(Array.from(short).length, MOBILE_TITLE_MAX_CHARS + 1);
  assert.ok(short.endsWith('…'));
  assert.ok(title.startsWith(short.slice(0, -1)));
});

test('emoji 不会被截成半个', () => {
  assert.equal(shortenMobileTitle('一二三四五六七八九十一二三四五🙂', 14), '一二三四五六七八九十一二三四…');
});
