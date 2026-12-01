import test from 'node:test';
import assert from 'node:assert/strict';
import {
  SPACE_HOLD_MS,
  canStartSpaceHold,
  formatHoldRemaining,
  isSpaceHoldCancelledByKey,
  resolveSpaceHold,
  spaceHoldProgress,
  shouldShowHoldProgress,
} from '../src/speech/spaceHold.ts';
import { focusOwnsSpace } from '../src/components/conversation/useSpaceHold.ts';

const key = (over = {}) => ({
  code: 'Space',
  repeat: false,
  ctrlKey: false,
  metaKey: false,
  altKey: false,
  shiftKey: false,
  isComposing: false,
  ...over,
});

const idle = { hasDraft: false, focusedInText: false };

test('空输入坞的非重复空格才能作为唤醒起点', () => {
  assert.equal(canStartSpaceHold(key(), idle), true);
});

test('打字误触：有草稿/附件或焦点在文本框时不唤醒', () => {
  assert.equal(canStartSpaceHold(key(), { hasDraft: true, focusedInText: false }), false);
  assert.equal(canStartSpaceHold(key(), { hasDraft: false, focusedInText: true }), false);
});

test('组合键、重复键、输入法组合态一律不唤醒', () => {
  assert.equal(canStartSpaceHold(key({ ctrlKey: true }), idle), false);
  assert.equal(canStartSpaceHold(key({ metaKey: true }), idle), false);
  assert.equal(canStartSpaceHold(key({ altKey: true }), idle), false);
  assert.equal(canStartSpaceHold(key({ shiftKey: true }), idle), false);
  assert.equal(canStartSpaceHold(key({ repeat: true }), idle), false);
  assert.equal(canStartSpaceHold(key({ isComposing: true }), idle), false);
});

test('非空格键与被别的监听消费的事件不唤醒', () => {
  assert.equal(canStartSpaceHold(key({ code: 'KeyA' }), idle), false);
  assert.equal(canStartSpaceHold(key({ defaultPrevented: true }), idle), false);
});

test('蓄力期间按任意其它键或修饰键立即取消，Space 重复键保留蓄力', () => {
  assert.equal(isSpaceHoldCancelledByKey(key({ repeat: true })), false);
  assert.equal(isSpaceHoldCancelledByKey(key({ code: 'KeyA' })), true);
  assert.equal(isSpaceHoldCancelledByKey(key({ code: 'Escape' })), true);
  assert.equal(isSpaceHoldCancelledByKey(key({ ctrlKey: true })), true);
  assert.equal(isSpaceHoldCancelledByKey(key({ altKey: true })), true);
  assert.equal(isSpaceHoldCancelledByKey(key({ metaKey: true })), true);
});

test('到 3 秒才算唤醒，不足或被拒绝一律取消', () => {
  assert.equal(resolveSpaceHold(true, SPACE_HOLD_MS), 'triggered');
  assert.equal(resolveSpaceHold(true, SPACE_HOLD_MS + 40), 'triggered');
  assert.equal(resolveSpaceHold(true, SPACE_HOLD_MS - 1), 'cancelled');
  assert.equal(resolveSpaceHold(false, SPACE_HOLD_MS), 'cancelled');
});

test('进度钳在 0 到 1，非法时长按 0 处理', () => {
  assert.equal(spaceHoldProgress(0), 0);
  assert.equal(spaceHoldProgress(-1), 0);
  assert.equal(spaceHoldProgress(Number.NaN), 0);
  assert.equal(spaceHoldProgress(SPACE_HOLD_MS / 2), 0.5);
  assert.equal(spaceHoldProgress(SPACE_HOLD_MS * 2), 1);
});

test('蓄力倒计时格式化稳定且下限 0.1s', () => {
  assert.equal(formatHoldRemaining(0), '3.0s');
  assert.equal(formatHoldRemaining(0.5), '1.5s');
  assert.equal(formatHoldRemaining(0.99), '0.1s');
  assert.equal(formatHoldRemaining(1), '0.1s');
});

test('进度只在按住后且未到点之间显示', () => {
  assert.equal(shouldShowHoldProgress(0), false);
  assert.equal(shouldShowHoldProgress(600), true);
  assert.equal(shouldShowHoldProgress(SPACE_HOLD_MS), false);
});

test('弹窗、菜单、开关与链接等交互角色占住空格时不唤醒长按', () => {
  const prev = globalThis.HTMLElement;
  class FakeElement {
    constructor(tagName, { role = null, isContentEditable = false, inDialog = false } = {}) {
      this.tagName = tagName;
      this.isContentEditable = isContentEditable;
      this._role = role;
      this._inDialog = inDialog;
    }
    getAttribute(name) {
      return name === 'role' ? this._role : null;
    }
    closest() {
      return this._inDialog ? this : null;
    }
  }
  globalThis.HTMLElement = FakeElement;
  try {
    assert.equal(focusOwnsSpace(new FakeElement('DIV')), false);
    assert.equal(focusOwnsSpace(new FakeElement('A')), true);
    assert.equal(focusOwnsSpace(new FakeElement('SUMMARY')), true);
    assert.equal(focusOwnsSpace(new FakeElement('DIV', { role: 'switch' })), true);
    assert.equal(focusOwnsSpace(new FakeElement('DIV', { role: 'checkbox' })), true);
    assert.equal(focusOwnsSpace(new FakeElement('DIV', { role: 'tab' })), true);
    assert.equal(focusOwnsSpace(new FakeElement('DIV', { role: 'menuitem' })), true);
    assert.equal(focusOwnsSpace(new FakeElement('DIV', { inDialog: true })), true);
  } finally {
    globalThis.HTMLElement = prev;
  }
});
