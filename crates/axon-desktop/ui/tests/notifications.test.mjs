import test from 'node:test';
import assert from 'node:assert/strict';
import { INITIAL_CONVERSATION } from '../src/conversation/transcript/state.ts';
import { conversationReducer } from '../src/conversation/transcript/reducer.ts';

/*
 * 通知是会话级事实：不建轮次、跨轮按 correlationKey 折叠为一条、撤回后移除。
 * 这三条是契约里「桌面出现通知 cell」的硬约束，任何一条回退都会在这里变红。
 */

function frame(eventType, payload) {
  return {
    kind: 'frame',
    subscribeId: 'session-notifications:s1',
    eventType,
    cursor: null,
    replay: false,
    payloadJson: JSON.stringify(payload),
  };
}

function notification(notificationId, overrides = {}) {
  return {
    notificationId,
    kind: 'notification',
    title: 'Codex 进度',
    summary: '编译完成',
    status: 'running',
    icon: 'tool/codex',
    wake: false,
    atMs: 1_800_000_000_000,
    ...overrides,
  };
}

function apply(frames) {
  return conversationReducer(INITIAL_CONVERSATION, { type: 'frames', frames, nowMs: 1_800_000_000_000 });
}

test('同 correlationKey 连发 10 条只保留一条并取最新状态', () => {
  const frames = Array.from({ length: 10 }, (_, index) =>
    frame(
      'notification',
      notification(`notify-${index}`, {
        correlationKey: 'task:1',
        summary: `第 ${index + 1} 步`,
        status: index === 9 ? 'success' : 'running',
      }),
    ),
  );
  const state = apply(frames);
  assert.equal(state.notifications.length, 1);
  assert.equal(state.notifications[0].status, 'success');
  assert.equal(state.notifications[0].summary, '第 10 步');
  // 通知不借道任何轮次。
  assert.equal(state.turns.length, 0);
});

test('不同通知各自成卡，顺序按到达先后', () => {
  const state = apply([
    frame('notification', notification('a', { title: 'A' })),
    frame('notification', notification('b', { title: 'B' })),
  ]);
  assert.deepEqual(
    state.notifications.map((item) => item.title),
    ['A', 'B'],
  );
});

test('撤回事件移除对应卡片', () => {
  const state = apply([
    frame('notification', notification('a')),
    frame('notification', notification('b')),
    frame('notification.dismissed', { notificationId: 'a' }),
  ]);
  assert.deepEqual(
    state.notifications.map((item) => item.notificationId),
    ['b'],
  );
});

test('倒序到达时旧快照不覆盖同键的新状态', () => {
  const state = apply([
    frame(
      'notification',
      notification('a', { correlationKey: 'task:1', atMs: 2_000, status: 'success' }),
    ),
    frame(
      'notification',
      notification('a', { correlationKey: 'task:1', atMs: 1_000, status: 'running' }),
    ),
  ]);
  assert.equal(state.notifications.length, 1);
  assert.equal(state.notifications[0].status, 'success');
});

test('倒序到达 60 条时保留最新 50 条并按时序排列', () => {
  const frames = Array.from({ length: 60 }, (_, index) =>
    frame('notification', notification(`n${index}`, { atMs: 1_800_000_000_000 - index })),
  );
  const state = apply(frames);
  assert.equal(state.notifications.length, 50);
  // 最新一条（n0）必须还在：截断只能丢掉最旧的。
  assert.equal(state.notifications.at(-1).notificationId, 'n0');
  assert.equal(state.notifications[0].notificationId, 'n49');
  assert.ok(
    state.notifications.every((item, index, all) => index === 0 || all[index - 1].atMs < item.atMs),
  );
});
