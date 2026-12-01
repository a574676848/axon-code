/*
 * 关闭思考的线上写法。
 *
 * 值只有两种，语义由运行侧按协议落地：`protocol_default` 走各协议的原生 effort
 * （OpenAI 发 none，Anthropic 不发思考参数），`thinking_type` 改写为厂商的
 * thinking 关闭字段（Chat Completions 与 Anthropic 端点为 `thinking.type=disabled`，
 * Responses 端点为 `reasoning.effort=minimal`）。取值集合与 Rust 侧
 * `ThinkingOffWire::VALUES` 一致，新增取值必须两处同步。
 */

/** 关闭思考时向 Provider 下发的线上写法。 */
export type ThinkingOffWire = 'protocol_default' | 'thinking_type';

export const THINKING_OFF_WIRE_OPTIONS: readonly {
  value: ThinkingOffWire;
  label: string;
  hint: string;
}[] = [
  {
    value: 'protocol_default',
    label: '按协议默认',
    hint: 'OpenAI 发 none，Anthropic 不下发思考参数',
  },
  {
    value: 'thinking_type',
    label: '下发 thinking 关闭字段',
    hint: 'DeepSeek 与火山方舟关闭思考的写法',
  },
];

/** 取值兜底：旧载荷与未知值一律回落到协议默认。 */
export function normalizeThinkingOffWire(value: unknown): ThinkingOffWire {
  return value === 'thinking_type' ? 'thinking_type' : 'protocol_default';
}

/** 当前取值的说明，用于下拉项右侧补充文字。 */
export function thinkingOffWireHint(value: ThinkingOffWire): string {
  return (
    THINKING_OFF_WIRE_OPTIONS.find((option) => option.value === value)?.hint ?? ''
  );
}
