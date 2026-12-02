/*
 * 自动化列表的页签分档与空态口径。
 *
 * 默认档是「进行中」：空列表不等于后台没有任务，空态必须给出暂停与已结束的出口。
 * 已结束的任务读上次执行时刻，不再读一个已经收口的「下次」。
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import {
  DEFAULT_JOB_FILTER,
  JOB_FILTERS,
  jobEmptyState,
  jobFilterStatus,
  jobMomentText,
} from '../src/components/automation/listFilters.ts';

test('页签固定四档且默认落在进行中', () => {
  assert.deepEqual(
    JOB_FILTERS.map((item) => item.value),
    ['all', 'active', 'paused', 'completed'],
  );
  assert.deepEqual(
    JOB_FILTERS.map((item) => item.label),
    ['全部', '进行中', '已暂停', '已结束'],
  );
  assert.equal(DEFAULT_JOB_FILTER, 'active');
});

test('页签值原样作为网关状态参数，只有全部不筛', () => {
  assert.equal(jobFilterStatus('all'), '');
  assert.equal(jobFilterStatus('active'), 'active');
  assert.equal(jobFilterStatus('paused'), 'paused');
  assert.equal(jobFilterStatus('completed'), 'completed');
});

test('已结束读上次时刻，其余读下次时刻', () => {
  const at = new Date();
  at.setHours(9, 0, 0, 0);
  const clock = at.getTime();
  const clockText = `${at.getMonth() + 1}/${at.getDate()} 09:00`;

  assert.equal(
    jobMomentText({
      status: 'completed',
      lastRunAtMs: clock,
      nextRunAtMs: null,
    }),
    `上次 ${clockText}`,
  );
  assert.equal(
    jobMomentText({
      status: 'completed',
      lastRunAtMs: null,
      nextRunAtMs: null,
    }),
    '已结束',
  );
  assert.equal(
    jobMomentText({ status: 'active', nextRunAtMs: clock, lastRunAtMs: null }),
    `下次 ${clockText}`,
  );
  assert.equal(jobMomentText({ status: 'active', nextRunAtMs: null }), '未安排');
  assert.equal(
    jobMomentText({ status: 'paused', nextRunAtMs: clock }),
    `下次 ${clockText}`,
    '暂停不是结束，恢复后仍按原计划执行',
  );
});

test('四档空态各自说明去向', () => {
  assert.equal(jobEmptyState('all', false).title, '还没有自动化任务');
  assert.equal(jobEmptyState('all', false).action, 'create');
  assert.equal(jobEmptyState('active', false).title, '没有进行中的任务');
  assert.equal(jobEmptyState('active', false).action, 'create');
  assert.equal(jobEmptyState('paused', false).action, 'showAll');
  assert.equal(jobEmptyState('completed', false).title, '没有已结束的任务');
  assert.equal(jobEmptyState('completed', false).action, 'showAll');
});

test('搜索无匹配时优先给出清除搜索', () => {
  for (const filter of ['all', 'active', 'paused', 'completed']) {
    const state = jobEmptyState(filter, true);
    assert.equal(state.title, '没有匹配的任务');
    assert.equal(state.action, 'clearSearch');
  }
});
