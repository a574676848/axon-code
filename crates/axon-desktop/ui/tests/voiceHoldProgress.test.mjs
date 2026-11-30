/*
 * Space 长按 3 秒顶边蓄力轨与蓄力提示带：状态标记、填充比例与倒计时文案。
 */

import React from 'react';
import test from 'node:test';
import assert from 'node:assert/strict';
import { renderToStaticMarkup } from 'react-dom/server';
import { VoiceHoldProgress, VoiceHoldPrompt } from '../src/components/conversation/VoiceHoldProgress.tsx';

function renderRail(progress, closing = false) {
  return renderToStaticMarkup(React.createElement(VoiceHoldProgress, { progress, closing }));
}

function renderPrompt(progress, closing = false) {
  return renderToStaticMarkup(React.createElement(VoiceHoldPrompt, { progress, closing }));
}

test('未长按时进度轨是闲态且不填充', () => {
  const html = renderRail(0);
  assert.match(html, /data-voice-hold-progress="idle"/);
  assert.match(html, /scaleX\(0\)/);
  assert.match(html, /opacity-0/);
  assert.equal(renderPrompt(0), '');
});

test('按住时进度轨进入 hold 并按比例填充', () => {
  const html = renderRail(0.5);
  assert.match(html, /data-voice-hold-progress="hold"/);
  assert.match(html, /scaleX\(0\.5\)/);
  assert.match(html, /opacity-100/);
  assert.match(html, /bg-focus/);
});

test('关闭态蓄力使用琥珀收口语气与结束文案', () => {
  const rail = renderRail(0.4, true);
  assert.match(rail, /bg-gold/);
  const prompt = renderPrompt(0.4, true);
  assert.match(prompt, /data-voice-hold-prompt="closing"/);
  assert.ok(prompt.includes('继续按住空格结束语音'));
  assert.ok(prompt.includes('1.8s'));
});

test('填满即转满即开，比例钳在 1', () => {
  const html = renderRail(1.4);
  assert.match(html, /scaleX\(1\)/);
});

test('非法进度当作零，不画出乱值', () => {
  const html = renderRail(Number.NaN);
  assert.match(html, /data-voice-hold-progress="idle"/);
  assert.match(html, /scaleX\(0\)/);
  assert.equal(renderPrompt(Number.NaN), '');
});
