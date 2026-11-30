/*
 * 定时任务运行历史的三态结论：成功、已中断、失败。
 *
 * 中断既不是成功也不是失败，运行历史的标识、文案与摘要配色都按三态分派；旧记录没有
 * interrupted 字段时沿用成败两态，不把历史数据读成中断。
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import {
  cronRunDotState,
  cronRunLabel,
  cronRunOutcome,
  cronRunSummaryIsFailure,
} from '../src/components/automation/runOutcome.ts';

test('中断优先于成败：success 为真也按已中断读', () => {
  assert.equal(cronRunOutcome({ success: true, interrupted: true }), 'interrupted');
  assert.equal(cronRunOutcome({ success: false, interrupted: true }), 'interrupted');
});

test('没有 interrupted 列的旧记录沿用成败两态', () => {
  assert.equal(cronRunOutcome({ success: true }), 'succeeded');
  assert.equal(cronRunOutcome({ success: false }), 'failed');
});

test('三态各自的状态点与文案', () => {
  assert.equal(cronRunDotState('succeeded'), 'done');
  assert.equal(cronRunDotState('interrupted'), 'warning');
  assert.equal(cronRunDotState('failed'), 'error');
  assert.equal(cronRunLabel('succeeded'), '执行成功');
  assert.equal(cronRunLabel('interrupted'), '已中断');
  assert.equal(cronRunLabel('failed'), '执行失败');
});

test('只有失败把摘要染成危险色：中断的理由是事实说明', () => {
  assert.equal(cronRunSummaryIsFailure('failed'), true);
  assert.equal(cronRunSummaryIsFailure('interrupted'), false);
  assert.equal(cronRunSummaryIsFailure('succeeded'), false);
});
