import test from 'node:test';
import assert from 'node:assert/strict';
import {
  THINKING_OFF_WIRE_OPTIONS,
  normalizeThinkingOffWire,
} from '../src/thinkingOffWire.ts';
import { EMPTY_MODEL, mergeDiscoveredModels } from '../src/modelCatalog.ts';

test('关闭思考只有两档，取值与 Rust 侧同一份集合', () => {
  assert.deepEqual(
    THINKING_OFF_WIRE_OPTIONS.map((option) => option.value),
    ['protocol_default', 'thinking_type'],
  );
});

test('下拉只给口语名称，不铺接口细节', () => {
  assert.deepEqual(
    THINKING_OFF_WIRE_OPTIONS.map((option) => option.label),
    ['默认', 'DeepSeek、豆包'],
  );
  for (const option of THINKING_OFF_WIRE_OPTIONS) {
    assert.ok(
      option.label.length <= 12,
      `${option.value} 的显示名过长，界面读起来像配置文档`,
    );
  }
});

test('未知或缺失的取值回落到默认', () => {
  assert.equal(normalizeThinkingOffWire('thinking_type'), 'thinking_type');
  assert.equal(normalizeThinkingOffWire('bogus'), 'protocol_default');
  assert.equal(normalizeThinkingOffWire(undefined), 'protocol_default');
});

test('从上游采纳的新模型沿用默认的关闭思考方式', () => {
  assert.equal(EMPTY_MODEL.thinking_off_wire, 'protocol_default');
  const next = mergeDiscoveredModels([], [{ id: 'deepseek-v4.1-flash' }], 'volcengine-ark');
  assert.equal(next[0].thinking_off_wire, 'protocol_default');
});
