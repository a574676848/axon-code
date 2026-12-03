import test from 'node:test';
import assert from 'node:assert/strict';
import { computeKeyboardInset, isImeComposingKey } from '../src/layout/useViewportInsets.ts';

test('软键盘抬起超过阈值时计算底部避让高度，微小变化返回 0', () => {
  assert.equal(computeKeyboardInset(900, 580, 0), 320);
  assert.equal(computeKeyboardInset(900, 620, 20), 260);
  assert.equal(computeKeyboardInset(900, 870, 0), 0);
  assert.equal(computeKeyboardInset(Number.NaN, 500, 0), 0);
});

test('中文等 IME 组词按键判定不受误伤', () => {
  assert.equal(isImeComposingKey({ isComposing: true }), true);
  assert.equal(isImeComposingKey({ nativeEvent: { isComposing: true } }), true);
  assert.equal(isImeComposingKey({ keyCode: 229 }), true);
  assert.equal(isImeComposingKey({ isComposing: false, keyCode: 13 }), false);
});
