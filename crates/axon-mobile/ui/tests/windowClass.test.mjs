import test from 'node:test';
import assert from 'node:assert/strict';
import { classifyWindow } from '../src/layout/windowClass.ts';

test('竖屏手机宽度一律归入 compact', () => {
  assert.equal(classifyWindow(375, 667), 'compact');
  assert.equal(classifyWindow(412, 915), 'compact');
  assert.equal(classifyWindow(599, 900), 'compact');
});

test('大屏手机横屏高度不足 480 时强制归入 compact 防止多栏压扁正文', () => {
  assert.equal(classifyWindow(915, 412), 'compact');
  assert.equal(classifyWindow(844, 390), 'compact');
  assert.equal(classifyWindow(760, 479), 'compact');
});

test('折叠屏与 iPad 竖屏归入 medium', () => {
  assert.equal(classifyWindow(600, 480), 'medium');
  assert.equal(classifyWindow(768, 1024), 'medium');
  assert.equal(classifyWindow(839, 900), 'medium');
});

test('iPad 横屏与宽分屏归入 expanded', () => {
  assert.equal(classifyWindow(840, 480), 'expanded');
  assert.equal(classifyWindow(1024, 768), 'expanded');
  assert.equal(classifyWindow(1366, 1024), 'expanded');
});
