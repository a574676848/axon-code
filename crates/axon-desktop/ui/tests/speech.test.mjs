import test from 'node:test';
import assert from 'node:assert/strict';
import { SEGMENT_MAX_CHARS, splitSpeechSegments } from '../src/speech/segments.ts';

/*
 * 语音文本分段契约：长文按句切分并受单段上限约束，短句合并避免频繁请求。
 */

test('长文按句分段：每段都不超过上限，且拼回原文顺序不变', () => {
  const long =
    '第一句话说明背景。第二句话给出结论！第三句话补充限制？' +
    '再来一段很长的描述，'.repeat(30) +
    '收尾。';
  const segments = splitSpeechSegments(long, 60);
  assert.ok(segments.length > 1, '长文应被切成多段');
  for (const segment of segments) {
    assert.ok(segment.length <= 60, `分段超长: ${segment.length}`);
  }
  assert.equal(segments.join(''), long);
});

test('短句合并成一段，避免一句一个合成请求', () => {
  const segments = splitSpeechSegments('好。行。可以。', 120);
  assert.deepEqual(segments, ['好。行。可以。']);
  assert.deepEqual(splitSpeechSegments('   '), []);
});

test('默认上限常量为正整数并可直接分段', () => {
  assert.ok(SEGMENT_MAX_CHARS > 0);
  const text = '甲'.repeat(SEGMENT_MAX_CHARS + 40) + '。';
  const segments = splitSpeechSegments(text);
  assert.ok(segments.length >= 2);
  for (const segment of segments) {
    assert.ok(segment.length <= SEGMENT_MAX_CHARS);
  }
});
