/*
 * 语音设置页的纯函数与权威默认选项。
 *
 * 抽离成无 React 依赖模块，既保持页面组件精炼，也能在 `npm test` 里直接验证
 * 选项归一化、供应商默认值联动、草稿转换与表单校验口径。
 */

import type {
  VoiceChannelDto,
  VoiceChannelInput,
  VoiceModelDto,
  VoiceModelInput,
} from '../../voiceTypes';

/** 下拉项结构（与 `SelectOption` 兼容，独立定义以避免测试路径耦合 UI 模块）。 */
export interface VoiceSelectOption {
  value: string;
  label: string;
  hint?: string;
}

/** 支持的语音供应商协议清单（一期：火山引擎与阿里百炼）。 */
export const DEFAULT_VOICE_PROTOCOLS = ['volcengine-ark-multimodal', 'dashscope'] as const;
/** 传输链路兜底清单。 */
export const DEFAULT_VOICE_TRANSPORTS = ['websocket', 'http'] as const;
/** 语音能力角色清单（识别与合成）。 */
export const DEFAULT_VOICE_ROLES = ['asr', 'tts'] as const;

interface ProtocolMeta {
  label: string;
  defaultBaseUrl: string;
  defaultApiKeyEnv: string;
  baseUrlHint: string;
}

const PROTOCOL_META: Record<string, ProtocolMeta> = {
  'volcengine-ark-multimodal': {
    label: '火山引擎',
    defaultBaseUrl: 'wss://openspeech.bytedance.com',
    defaultApiKeyEnv: 'ARK_KEY',
    baseUrlHint:
      '填根域名即可同时承载 ASR 与 TTS，也可填控制台完整流式地址；请勿使用 https://ark.cn-beijing.volces.com/api/v3',
  },
  dashscope: {
    label: '阿里百炼',
    defaultBaseUrl: 'wss://dashscope.aliyuncs.com/api-ws/v1/inference',
    defaultApiKeyEnv: 'DASHSCOPE_API_KEY',
    baseUrlHint: '默认走阿里百炼实时语音推理地址，也可按控制台填写工作区专属地址',
  },
};

const ROLE_LABELS: Record<string, { label: string; hint: string }> = {
  asr: { label: '语音识别 (ASR)', hint: '流式转写' },
  tts: { label: '语音合成 (TTS)', hint: '流式播报' },
};

/** 新建语音供应商的初始值（默认填入火山引擎接入基址与密钥变量名）。 */
export const EMPTY_VOICE_CHANNEL: VoiceChannelInput = {
  name: '',
  enabled: true,
  protocol: 'volcengine-ark-multimodal',
  baseUrl: PROTOCOL_META['volcengine-ark-multimodal'].defaultBaseUrl,
  apiKeyEnv: PROTOCOL_META['volcengine-ark-multimodal'].defaultApiKeyEnv,
  wireTransport: 'websocket',
  websocketUrl: '',
  priority: 0,
  weight: 1,
};

/** 新建语音产品的初始值。 */
export const EMPTY_VOICE_MODEL: VoiceModelInput = {
  name: '',
  id: '',
  role: 'tts',
  voice: '',
  speechRate: 0,
  priority: 0,
  weight: 1,
};

/** 合并权威候选与当前已存值，避免下拉受控值失配。 */
function mergeValues(
  primary: readonly string[] | undefined,
  fallback: readonly string[],
  current?: string,
): string[] {
  const base = primary !== undefined && primary.length > 0 ? [...primary] : [...fallback];
  if (current !== undefined && current.trim().length > 0 && !base.includes(current)) {
    base.push(current);
  }
  return base;
}

/** 供应商中文名（用于卡片标签）。 */
export function voiceProtocolLabel(protocol: string): string {
  return PROTOCOL_META[protocol]?.label ?? protocol;
}

/** 构造供应商协议选项。 */
export function voiceProtocolOptions(
  protocols?: readonly string[],
  current?: string,
): VoiceSelectOption[] {
  return mergeValues(protocols, DEFAULT_VOICE_PROTOCOLS, current).map((value) => ({
    value,
    label: PROTOCOL_META[value]?.label ?? value,
    hint: PROTOCOL_META[value] !== undefined ? value : undefined,
  }));
}

/** 构造传输链路选项。 */
export function voiceTransportOptions(
  transports?: readonly string[],
  current?: string,
): VoiceSelectOption[] {
  return mergeValues(transports, DEFAULT_VOICE_TRANSPORTS, current).map((value) => ({
    value,
    label: value,
    hint: value === 'websocket' ? '长连接流式' : value === 'http' ? 'HTTP 请求' : undefined,
  }));
}

/** 构造语音能力角色选项（仅 ASR / TTS）。 */
export function voiceRoleOptions(
  roles?: readonly string[],
  current?: string,
): VoiceSelectOption[] {
  return mergeValues(roles, DEFAULT_VOICE_ROLES, current).map((value) => ({
    value,
    label: ROLE_LABELS[value]?.label ?? value,
    hint: ROLE_LABELS[value]?.hint,
  }));
}

/** 角色中文短标签，用于产品行徽标。 */
export function voiceRoleBadge(role: string): string {
  switch (role) {
    case 'tts':
      return '语音合成';
    case 'asr':
      return '语音识别';
    default:
      return role.length > 0 ? role : '未设能力';
  }
}

/** 切换供应商协议时，仅在地址与密钥变量仍为空或上一家默认值时自动联动更新。 */
export function applyVoiceProtocolDefaults(
  current: VoiceChannelInput,
  nextProtocol: string,
): VoiceChannelInput {
  const prevMeta = PROTOCOL_META[current.protocol];
  const nextMeta = PROTOCOL_META[nextProtocol];
  const currentUrl = current.baseUrl.trim();
  const currentEnv = (current.apiKeyEnv ?? '').trim();

  const shouldReplaceUrl =
    currentUrl.length === 0 || (prevMeta !== undefined && currentUrl === prevMeta.defaultBaseUrl);
  const shouldReplaceEnv =
    currentEnv.length === 0 ||
    (prevMeta !== undefined && currentEnv === prevMeta.defaultApiKeyEnv);

  return {
    ...current,
    protocol: nextProtocol,
    baseUrl: shouldReplaceUrl && nextMeta !== undefined ? nextMeta.defaultBaseUrl : current.baseUrl,
    apiKeyEnv:
      shouldReplaceEnv && nextMeta !== undefined ? nextMeta.defaultApiKeyEnv : current.apiKeyEnv,
  };
}

/** 按协议给出的密钥变量名占位提示。 */
export function apiKeyEnvPlaceholder(protocol: string): string {
  const meta = PROTOCOL_META[protocol];
  return meta !== undefined ? `例如 ${meta.defaultApiKeyEnv}` : '例如 VOICE_API_KEY';
}

/** 按协议给出的接口地址占位提示。 */
export function baseUrlPlaceholder(protocol: string): string {
  return PROTOCOL_META[protocol]?.defaultBaseUrl ?? 'wss://example.com/voice';
}

/** 按协议给出的接口地址辅助说明。 */
export function voiceBaseUrlHint(protocol: string): string | undefined {
  return PROTOCOL_META[protocol]?.baseUrlHint;
}

/** 按供应商与能力角色给出的产品 ID / Resource-Id 占位提示。 */
export function voiceModelIdPlaceholder(protocol: string, role: string): string {
  if (protocol === 'volcengine-ark-multimodal') {
    return role === 'asr'
      ? '如 volc.seedasr.sauc.duration 或 doubao-seed-asr-2.0'
      : '如 seed-tts-2.0 或 doubao-seed-tts-2.0';
  }
  if (protocol === 'dashscope') {
    return role === 'asr'
      ? '如 qwen-audio-3.1-asr-flash-filetrans'
      : '如 qwen-audio-3.1-tts-plus';
  }
  return '填写上游语音产品 ID 或 Resource-Id';
}

/** 按供应商给出的音色占位提示（仅 TTS 使用）。 */
export function voiceSpeakerPlaceholder(protocol: string): string {
  if (protocol === 'volcengine-ark-multimodal') {
    return '必填，如 zh_female_shuangkuaisisi_uranus_bigtts';
  }
  if (protocol === 'dashscope') {
    return '必填，如 Cherry 或 longanlingxin_v3.1';
  }
  return '必填，填写官方音色 ID';
}

/** 把已登记语音供应商转为可编辑草稿。 */
export function toVoiceChannelInput(channel: VoiceChannelDto): VoiceChannelInput {
  return {
    name: channel.name,
    enabled: channel.enabled,
    protocol: channel.protocol,
    baseUrl: channel.baseUrl,
    apiKeyEnv: channel.apiKeyEnv ?? '',
    wireTransport: channel.wireTransport,
    websocketUrl: channel.websocketUrl ?? '',
    priority: channel.priority,
    weight: Math.max(1, channel.weight),
  };
}

/** 把已登记语音产品转为可编辑草稿。 */
export function toVoiceModelInput(model: VoiceModelDto): VoiceModelInput {
  return {
    name: model.name,
    id: model.id,
    role: model.role,
    voice: model.voice,
    speechRate: model.speechRate,
    priority: model.priority,
    weight: Math.max(1, model.weight),
  };
}

/** 判断 URL 是否具备受支持的协议前缀。 */
function hasSupportedScheme(raw: string): boolean {
  return (
    raw.startsWith('ws://') ||
    raw.startsWith('wss://') ||
    raw.startsWith('http://') ||
    raw.startsWith('https://')
  );
}

/**
 * 提交前即时校验供应商与名下产品草稿。
 *
 * 返回首条可读中文错误；通过时返回 null。后端依然做权威校验，
 * 这里只是把常见拼写与必填疏漏拦在本地，让提示即时落在当前卡片内。
 */
export function validateVoiceChannelDraft(
  channel: VoiceChannelInput,
  models: readonly VoiceModelInput[],
  otherChannelNames: readonly string[],
  otherModelNames: readonly string[],
): string | null {
  const channelName = channel.name.trim();
  if (channelName.length === 0) {
    return '请填写供应商名称';
  }
  if (otherChannelNames.includes(channelName)) {
    return `语音供应商名称重复：${channelName}`;
  }
  if (!DEFAULT_VOICE_PROTOCOLS.includes(channel.protocol.trim() as (typeof DEFAULT_VOICE_PROTOCOLS)[number])) {
    return `暂不支持该语音供应商协议：${channel.protocol}`;
  }
  const baseUrl = channel.baseUrl.trim();
  if (baseUrl.length === 0) {
    return '请填写接口地址';
  }
  if (!hasSupportedScheme(baseUrl)) {
    return '接口地址必须以 ws://、wss://、http:// 或 https:// 开头';
  }
  const wsUrl = (channel.websocketUrl ?? '').trim();
  if (wsUrl.length > 0 && !hasSupportedScheme(wsUrl)) {
    return 'WebSocket 地址必须以 ws://、wss://、http:// 或 https:// 开头';
  }

  const seenModels = new Set<string>();
  for (let index = 0; index < models.length; index += 1) {
    const model = models[index];
    const order = index + 1;
    const modelName = model.name.trim();
    if (modelName.length === 0) {
      return `第 ${order} 条语音产品缺少名称`;
    }
    if (seenModels.has(modelName) || otherModelNames.includes(modelName)) {
      return `语音产品名称重复：${modelName}`;
    }
    seenModels.add(modelName);
    if (model.id.trim().length === 0) {
      return `语音产品 ${modelName} 缺少产品 ID 或 Resource-Id`;
    }
    const role = model.role.trim();
    if (role !== 'asr' && role !== 'tts') {
      return `语音产品 ${modelName} 的能力类型只能是 asr 或 tts`;
    }
    if (role === 'tts' && model.voice.trim().length === 0) {
      return `语音合成产品 ${modelName} 必须填写音色`;
    }
    if (role === 'tts' && (model.speechRate < -50 || model.speechRate > 100)) {
      return `语音产品 ${modelName} 的语速必须在 -50 到 100 之间`;
    }
  }
  return null;
}

/** 规范化提交载荷：修剪空白，空可选字段归为 null，ASR 清理无效 TTS 参数。 */
export function normalizeVoiceSubmission(
  channel: VoiceChannelInput,
  models: readonly VoiceModelInput[],
): { channel: VoiceChannelInput; models: VoiceModelInput[] } {
  const apiKeyEnv = (channel.apiKeyEnv ?? '').trim();
  const websocketUrl = (channel.websocketUrl ?? '').trim();
  return {
    channel: {
      ...channel,
      name: channel.name.trim(),
      protocol: channel.protocol.trim(),
      baseUrl: channel.baseUrl.trim(),
      apiKeyEnv: apiKeyEnv.length > 0 ? apiKeyEnv : null,
      wireTransport: channel.wireTransport.trim(),
      websocketUrl: websocketUrl.length > 0 ? websocketUrl : null,
      weight: Math.max(1, channel.weight),
    },
    models: models.map((model) => {
      const role = model.role.trim();
      return {
        ...model,
        name: model.name.trim(),
        id: model.id.trim(),
        role,
        voice: role === 'asr' ? '' : model.voice.trim(),
        speechRate: role === 'asr' ? 0 : model.speechRate,
        weight: Math.max(1, model.weight),
      };
    }),
  };
}
