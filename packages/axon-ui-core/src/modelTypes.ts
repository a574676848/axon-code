import type { ThinkingOffWire } from './thinkingOffWire';

/*
 * 模型目录相关的类型。
 *
 * 这些类型只描述「供应商下的一条模型怎么连接上游」，与 `types.ts` 里其余领域类型
 * （会话、工作区、记忆等）没有依赖，放在独立模块避免 `types.ts` 继续膨胀。
 * `types.ts` 统一再导出，调用方仍可只从 `../types` 引入。
 */

/** 模型条目。 */
export interface ModelItem {
  name: string;
  id: string;
  provider: string;
  context_window: number;
  max_output_tokens?: number;
  supports_vision: boolean;
  /** 是否支持向量检索。 */
  supports_embedding: boolean;
  /** 向量维度；仅 supports_embedding 为 true 时有效。 */
  embedding_dimension: number;
  /** 是否要求历史助手消息逐条回传推理内容。 */
  requires_reasoning_content_on_assistant_messages: boolean;
  /** 关闭思考时的线上写法。 */
  thinking_off_wire: ThinkingOffWire;
}

/** 模型写入入参。 */
export interface ModelInput {
  name: string;
  id: string;
  provider: string;
  context_window: number;
  max_output_tokens?: number;
  supports_vision: boolean;
  /** 是否支持向量检索。 */
  supports_embedding: boolean;
  embedding_dimension: number;
  /** 是否要求历史助手消息逐条回传推理内容。 */
  requires_reasoning_content_on_assistant_messages: boolean;
  /** 关闭思考时的线上写法。 */
  thinking_off_wire: ThinkingOffWire;
}

/** 从上游探测到的候选模型。 */
export interface DiscoveredModel {
  id: string;
  name?: string;
  context_window?: number;
  max_output_tokens?: number;
}

/** 模型列表探测结果。 */
export interface DiscoverModelsResult {
  endpoint: string;
  models: DiscoveredModel[];
}

export type { ThinkingOffWire };
