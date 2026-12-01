/*
 * 关闭思考的线上写法。
 *
 * 值只有两种，语义由运行侧按协议落地：`protocol_default` 走各协议的原生 effort
 * （OpenAI 发 none，Anthropic 不发思考参数），`thinking_type` 改写为厂商的
 * thinking 关闭字段（Chat Completions 与 Anthropic 端点为 `thinking.type=disabled`，
 * Responses 端点为 `reasoning.effort=minimal`）。取值集合与 Rust 侧
 * `ThinkingOffWire::VALUES` 一致，新增取值必须两处同步。
 *
 * 界面只给业务口径：说清「什么时候需要改」，不铺接口字段名。
 */

/** 关闭思考时向 Provider 下发的线上写法。 */
export type ThinkingOffWire = 'protocol_default' | 'thinking_type';

export const THINKING_OFF_WIRE_OPTIONS: readonly {
  value: ThinkingOffWire;
  label: string;
}[] = [
  { value: 'protocol_default', label: '默认' },
  { value: 'thinking_type', label: 'DeepSeek、豆包' },
];

/** 取值兜底：旧载荷与未知值一律回落到协议默认。 */
export function normalizeThinkingOffWire(value: unknown): ThinkingOffWire {
  return value === 'thinking_type' ? 'thinking_type' : 'protocol_default';
}
