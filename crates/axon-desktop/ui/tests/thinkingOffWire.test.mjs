import test from 'node:test';
import assert from 'node:assert/strict';
import {
  THINKING_OFF_WIRE_OPTIONS,
  normalizeThinkingOffWire,
  thinkingOffWireHint,
} from '../src/thinkingOffWire.ts';
import { EMPTY_MODEL, mergeDiscoveredModels } from '../src/modelCatalog.ts';

test('关闭思考写法只有两档，取值与 Rust 侧同一份集合', () => {
  assert.deepEqual(
    THINKING_OFF_WIRE_OPTIONS.map((option) => option.value),
    ['protocol_default', 'thinking_type'],
  );
});

test('未知或缺失的取值回落到按协议默认', () => {
  assert.equal(normalizeThinkingOffWire('thinking_type'), 'thinking_type');
  assert.equal(normalizeThinkingOffWire('bogus'), 'protocol_default');
  assert.equal(normalizeThinkingOffWire(undefined), 'protocol_default');
});

test('每一档都有可读名称与说明，不留空选项', () => {
  for (const option of THINKING_OFF_WIRE_OPTIONS) {
    assert.ok(option.label.length > 0, `${option.value} 缺少显示名`);
    assert.ok(thinkingOffWireHint(option.value).length > 0, `${option.value} 缺少说明`);
  }
});

test('从上游采纳的新模型沿用协议默认的关闭思考写法', () => {
  assert.equal(EMPTY_MODEL.thinking_off_wire, 'protocol_default');
  const next = mergeDiscoveredModels([], [{ id: 'deepseek-v4.1-flash' }], 'volcengine-ark');
  assert.equal(next[0].thinking_off_wire, 'protocol_default');
});
