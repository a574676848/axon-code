import React from 'react';
import {
  BrainIcon,
  ChartIcon,
  ChecklistIcon,
  DatabaseIcon,
  GaugeIcon,
  GlobeIcon,
  PriceTagIcon,
  PulseIcon,
  SettingsIcon,
  SkillIcon,
  SlidersIcon,
  ToolIcon,
  UserIcon,
} from '../../icons';
import type { SettingsSection } from '../../types';

export interface SettingsSectionSpec {
  id: SettingsSection;
  label: string;
  /** 分区说明：一句话讲清这一屏管什么。 */
  description: string;
  /** 分区底部的状态行文案。 */
  footer: string;
  icon: React.FC<{ size?: number; className?: string }>;
  prefixes: string[];
}

export const SETTINGS_SECTIONS: SettingsSectionSpec[] = [
  {
    id: 'connection',
    label: '连接',
    description: '连接档案与后台服务',
    footer: '',
    icon: GlobeIcon,
    prefixes: [],
  },
  {
    id: 'general',
    label: '通用设置',
    description: '对话模型、推理强度与子代理并发等运行偏好',
    footer: '每一项改动即时写入 config.toml',
    icon: SlidersIcon,
    prefixes: ['agent.'],
  },
  {
    id: 'voice',
    label: '语音',
    description: '输入设备、前台模型与语音供应商',
    footer: '每一项改动即时写入 config.toml',
    icon: PulseIcon,
    prefixes: [],
  },
  {
    id: 'models',
    label: '模型',
    description: '供应商连接参数与它名下的模型清单',
    footer: '每一项改动即时写入 config.toml',
    icon: DatabaseIcon,
    prefixes: [],
  },
  {
    id: 'pricing',
    label: '模型定价',
    description: '按模型匹配式配置单价，用量看板据此计算成本',
    footer: '',
    icon: PriceTagIcon,
    prefixes: [],
  },
  {
    id: 'balancer',
    label: '负载均衡',
    description: '通道熔断与亲和时长',
    footer: '每一项改动即时写入 config.toml',
    icon: GaugeIcon,
    prefixes: ['channel_balancer.'],
  },
  {
    id: 'remote',
    label: '远控',
    description: '服务监听、外网穿透与移动端推送',
    footer: '每一项改动即时写入 config.toml',
    icon: PulseIcon,
    prefixes: ['remote.'],
  },
  {
    id: 'memory',
    label: '记忆',
    description: '长期记忆的向量检索与嵌入模型',
    footer: '每一项改动即时写入 config.toml',
    icon: BrainIcon,
    prefixes: ['memory.', 'skills.'],
  },
  {
    id: 'mcp',
    label: 'MCP',
    description: '本地进程与远端端点两类服务器',
    footer: '每一项改动即时写入 .mcp.json',
    icon: ToolIcon,
    prefixes: [],
  },
  {
    id: 'skills',
    label: '技能',
    description: '技能目录中的只读清单',
    footer: '',
    icon: SkillIcon,
    prefixes: [],
  },
  {
    id: 'soul',
    label: '人设',
    description: '长期人设与价值观，作用于所有会话',
    footer: '',
    icon: UserIcon,
    prefixes: [],
  },
  {
    id: 'agents',
    label: '行为',
    description: '全局行为约束，作用于所有会话',
    footer: '',
    icon: ChecklistIcon,
    prefixes: [],
  },
  {
    id: 'usage',
    label: '用量统计',
    description: '请求、Token、延迟与成本的观测',
    footer: '',
    icon: ChartIcon,
    prefixes: [],
  },
  {
    id: 'system',
    label: '系统设置',
    description: '外壳偏好与客户端行为',
    footer: '',
    icon: SettingsIcon,
    prefixes: [],
  },
  {
    id: 'about',
    label: '关于',
    description: '产品身份、版本与发布渠道',
    footer: '',
    icon: GlobeIcon,
    prefixes: [],
  },
];

/** 逐项配置的分区：这些分区的正文来自 config.specs。 */
export const PREFIX_SETTINGS_SECTIONS = new Set<SettingsSection>([
  'general',
  'balancer',
  'remote',
  'memory',
]);

/** 把任意配置值转成界面可编辑的字符串。 */
export function toEditableConfigString(value: unknown): string {
  if (value === null || value === undefined) return '';
  if (typeof value === 'string') return value;
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  if (Array.isArray(value)) return value.map((item) => String(item)).join(',');
  return JSON.stringify(value);
}
