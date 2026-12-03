import test from 'node:test';
import assert from 'node:assert/strict';
import {
  dispatchAppBackground,
  dispatchMobileBack,
  dispatchNewIntent,
  registerBackHandler,
  registerBackgroundHandler,
  registerNewIntentHandler,
  shouldSuppressContextMenu,
} from '../src/layout/nativeBridge.ts';

test('非文本控件与壳层禁止长按右键菜单，输入框与可选正文保留系统选区菜单', () => {
  assert.equal(shouldSuppressContextMenu('BUTTON', false), true);
  assert.equal(shouldSuppressContextMenu('DIV', false), true);
  assert.equal(shouldSuppressContextMenu('IMG', false), true);
  assert.equal(shouldSuppressContextMenu('INPUT', false), false);
  assert.equal(shouldSuppressContextMenu('textarea', false), false);
  assert.equal(shouldSuppressContextMenu('SPAN', true), false);
  assert.equal(shouldSuppressContextMenu('PRE', true), false);
});

test('系统返回拦截栈按后进先出执行，全部注销后返回 false 交由原生退后台', () => {
  assert.equal(dispatchMobileBack(), false);

  const trace = [];
  const offBase = registerBackHandler(() => {
    trace.push('base');
    return true;
  });
  const offSheet = registerBackHandler(() => {
    trace.push('sheet');
    return true;
  });

  assert.equal(dispatchMobileBack(), true);
  assert.deepEqual(trace, ['sheet']);

  offSheet();
  assert.equal(dispatchMobileBack(), true);
  assert.deepEqual(trace, ['sheet', 'base']);

  offBase();
  assert.equal(dispatchMobileBack(), false);
});

test('切后台回调在系统触发时实时执行并可准确注销', () => {
  let count = 0;
  const off = registerBackgroundHandler(() => {
    count += 1;
  });
  dispatchAppBackground();
  assert.equal(count, 1);
  off();
  dispatchAppBackground();
  assert.equal(count, 1);
});

test('前台新 Intent 回调可准确触发并注销', () => {
  let count = 0;
  const off = registerNewIntentHandler(() => {
    count += 1;
  });
  dispatchNewIntent();
  assert.equal(count, 1);
  off();
  dispatchNewIntent();
  assert.equal(count, 1);
});
