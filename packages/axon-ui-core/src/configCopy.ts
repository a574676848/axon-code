import type { ConfigKeySpec } from './types';

/*
 * 配置项的中文产品化文案。
 *
 * 界面只呈现这里的文案，不直接把配置键或带英文标识的原始描述抛给用户：
 * 标签是一句话能读懂的中文名称，说明是一行补充，不出现 name / id / catalog
 * 这类实现词汇。新增配置键时在此登记，缺失时回落到清洗后的描述。
 */

/** 单个配置项的文案。 */
interface ConfigCopy {
  /** 中文标签。 */
  label: string;
  /** 一行补充说明；不需要补充时省略。 */
  detail?: string;
}

/** 多行长文本输入形态配置。 */
export interface MultilineFieldSpec {
  /** 初始显示行数。 */
  rows: number;
  /** 占位示例文案。 */
  placeholder: string;
  /** 是否使用等宽字体展示地址与网址。 */
  mono?: boolean;
}

/** 与配置项绑定的固定环境变量密钥按钮。 */
export interface ConfigSecretAction {
  /** 写入 `.env` 的目标环境变量名。 */
  envVar: string;
  /** 按钮中文文案。 */
  buttonLabel: string;
}

/** 按配置键登记的文案。 */
const CONFIG_COPY: Record<string, ConfigCopy> = {
  // 通用设置
  'agent.default_model': { label: '主模型', detail: '默认使用的对话模型' },
  'agent.fast_model': { label: '快速模型', detail: '处理轻量请求的模型' },
  'agent.reasoning_effort': { label: '推理强度', detail: '主模型的思考深度' },
  'agent.log_level': { label: '日志级别', detail: '记录日志的详细程度' },
  'agent.max_subagent_threads': {
    label: '子代理线程上限',
    detail: '单个会话可并发的子代理数量',
  },
  'agent.max_subagent_active_turns': {
    label: '并发子代理上限',
    detail: '单个会话同时运行的子代理数量',
  },
  // 负载均衡
  'channel_balancer.failure_threshold': {
    label: '熔断失败次数',
    detail: '连续失败多少次后暂停该通道',
  },
  'channel_balancer.cooldown_ms': { label: '熔断冷却时长', detail: '暂停多久后恢复，单位毫秒' },
  'channel_balancer.affinity_ttl_ms': {
    label: '通道亲和时长',
    detail: '同一任务固定走同一通道的时长，单位毫秒',
  },

  // 记忆
  'memory.embedding.enabled': { label: '启用记忆检索', detail: '是否开启长期记忆的向量检索' },
  'memory.embedding.model': { label: '向量模型', detail: '用于记忆检索的嵌入模型' },

  // 远控
  'remote.gateway.http_bind': {
    label: '服务监听地址',
    detail: '本机与局域网连接的地址和端口，改到局域网地址后自动可被同网设备发现',
  },
  'remote.tunnel.enabled': {
    label: '开启外网穿透',
    detail: '开启后可经中继端到端加密访问，无需公网地址或路由端口转发',
  },
  'remote.tunnel.relay_urls': {
    label: '中继服务器地址',
    detail: '支持填写多个中继地址，每行一个或用逗号分隔',
  },
  'remote.push.enabled': {
    label: '开启离线消息推送',
    detail: '手机端离开应用后，通过系统通知提醒新回复和待回答提问',
  },
  'remote.push.relay_url': {
    label: '推送转发地址',
    detail: '苹果与安卓系统推送所需的转发服务地址，其他推送方式可留空',
  },
  'remote.push.default_privacy_mode': {
    label: '通知预览内容',
    detail: '决定锁屏和通知栏是否展示对话内容摘要',
  },
};

/** 枚举配置项的中文下拉选项映射：UI 展示中文，写入配置仍保留后端英文枚举。 */
const CONFIG_OPTION_LABELS: Record<string, Record<string, string>> = {
  'agent.reasoning_effort': {
    none: '不开启',
    minimal: '极简',
    low: '较低',
    medium: '适中',
    high: '较高',
    xhigh: '极高',
    max: '最高',
  },
  'agent.log_level': {
    trace: '追踪（最详细）',
    debug: '调试',
    info: '信息',
    warn: '警告（默认）',
    error: '仅错误',
  },
  'remote.push.default_privacy_mode': {
    redacted: '隐藏正文，仅提示状态',
    summary: '附带简短摘要',
  },
};

/** 适合多行输入与纵向拉伸展示的长文本配置项。 */
const CONFIG_MULTILINE_SPECS: Record<string, MultilineFieldSpec> = {
  'remote.tunnel.relay_urls': {
    rows: 3,
    placeholder: 'wss://relay.example.com/relay/v1/ws\n支持每行一个或用逗号分隔',
    mono: true,
  },
  'remote.push.relay_url': {
    rows: 2,
    placeholder: 'https://push-relay.example.com',
    mono: true,
  },
};

/** 关联固定环境变量凭据的便捷配置入口。 */
const CONFIG_SECRET_ACTIONS: Record<string, ConfigSecretAction> = {
  'remote.gateway.http_bind': {
    envVar: 'AXON_GATEWAY_API_TOKEN',
    buttonLabel: '配置管理员密钥',
  },
  'remote.push.relay_url': {
    envVar: 'AXON_PUSH_RELAY_TOKEN',
    buttonLabel: '配置转发密钥',
  },
};

/** 判断配置键是否已登记中文产品化文案。 */
export function hasConfigCopy(key: string): boolean {
  return Object.hasOwn(CONFIG_COPY, key);
}

/** 取枚举选项的中文展示文案；未登记时回落原始枚举值。 */
export function configOptionLabel(key: string, value: string): string {
  return CONFIG_OPTION_LABELS[key]?.[value] ?? value;
}

/** 取多行可拉伸输入配置；非多行字段返回 null。 */
export function configMultilineSpec(key: string): MultilineFieldSpec | null {
  return CONFIG_MULTILINE_SPECS[key] ?? null;
}

/** 取绑定固定环境变量密钥的快捷入口；未绑定时返回 null。 */
export function configSecretAction(key: string): ConfigSecretAction | null {
  return CONFIG_SECRET_ACTIONS[key] ?? null;
}

/** 判断文本里是否含中文。 */
function hasChinese(text: string): boolean {
  return /[\u4e00-\u9fa5]/.test(text);
}

/** 去掉描述里的实现词汇，只保留面向用户的一句中文。 */
function cleanDescription(description: string): string {
  return description
    .replace(/`[^`]*`/g, '')
    .split(/[，,。；;：:（(]/)
    .map((piece) => piece.trim())
    .filter((piece) => piece.length > 0 && hasChinese(piece))
    .join('，');
}

/** 取配置项的中文标签。 */
export function configLabel(spec: ConfigKeySpec): string {
  const copy = CONFIG_COPY[spec.key];
  if (copy !== undefined) return copy.label;
  const cleaned = cleanDescription(spec.description);
  return cleaned.length > 0 ? cleaned : '未命名配置项';
}

/** 取配置项的一行说明；没有可读说明时返回空串。 */
export function configDetail(spec: ConfigKeySpec): string {
  const copy = CONFIG_COPY[spec.key];
  if (copy !== undefined) return copy.detail ?? '';
  return '';
}
