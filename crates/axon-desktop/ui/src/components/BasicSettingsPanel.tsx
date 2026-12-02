import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircleIcon,
  BrainIcon,
  ChartIcon,
  ChecklistIcon,
  CloseIcon,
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
} from '@axon/ui-core/icons';
import type { ConfigReadResult, SettingsSection } from '@axon/ui-core/types';
import { selectableChatModels, selectableEmbeddingModels } from '@axon/ui-core/modelCatalog';
import * as ipc from '@axon/ui-core/ipc';
import { Modal } from '@axon/ui-core/components/ui/overlays';
import { Button, IconButton } from '@axon/ui-core/components/ui/controls';
import { Banner, EmptyState, HairlineStack, LoadingState, Text } from '@axon/ui-core/components/ui/surfaces';
import { ConfigFieldRow } from './ConfigFieldRow';
import { ModelsSettings } from './settings/ProviderProfileCard';
import { ConnectionSettings } from './settings/ConnectionSettings';
import { McpSettings } from './settings/McpSettings';
import { SkillsSettings } from './settings/SkillsSettings';
import { PersonaStatusPanel } from './settings/PersonaStatusPanel';
import { DocumentEditor } from './settings/DocumentEditor';
import { SystemInfoSettings } from './settings/SystemInfoSettings';
import { SystemSettings } from './settings/SystemSettings';
import { UsageStatistics } from './settings/UsageStatistics';
import { PricingSettings } from './settings/PricingSettings';
import { HeaderDocumentAction } from './settings/HeaderDocumentAction';
import { SettingsHeaderProvider } from './settings/SettingsHeaderSlot';
import { VoiceSettings } from './settings/VoiceSettings';

/*
 * 设置弹窗：左侧二级分区，右侧正文。
 * 没有校验与保存按钮：每个配置项一经改动就立即写入权威配置，
 * 失败时就地给出错误条，并回滚显示。
 *
 * 所有分区共用一套面板尺寸与一条底部状态行：
 * 切换分区时窗口不跳动，短分区的空区也有明确的下沿。
 */

interface SectionSpec {
  id: SettingsSection;
  label: string;
  /** 分区说明：一句话讲清这一屏管什么。 */
  description: string;
  /** 分区底部的状态行文案。 */
  footer: string;
  icon: React.FC<{ size?: number; className?: string }>;
  prefixes: string[];
}

const SECTIONS: SectionSpec[] = [
  // 连接排在最前：它决定「此刻连的是谁」，其余分区都按这个前提才有意义。
  // 它不写 config.toml（档案由客户端自己的状态文件承载），因此 prefixes 为空，
  // 且**不得**加入 PREFIX_SECTIONS：拦住宿主读盘的正是那个集合，而不是空 prefixes。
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
  // 定价紧跟模型：价格的单位就是「每个模型每百万 Token 多少钱」。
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
    description: '通道熔断、亲和时长与遥测留存',
    footer: '每一项改动即时写入 config.toml',
    icon: GaugeIcon,
    prefixes: ['channel_balancer.'],
  },
  {
    id: 'remote',
    label: '远控',
    description: '网关监听地址与访问凭据',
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
    description: '桌面外壳偏好',
    footer: '',
    icon: SettingsIcon,
    prefixes: [],
  },
  // 关于排在系统设置之后：它只读、几乎不常改，放在配置类分区的末尾。
  {
    id: 'about',
    label: '关于',
    description: '产品身份、版本与发布渠道',
    footer: '',
    icon: GlobeIcon,
    prefixes: [],
  },
];

/** 把任意配置值转成界面可编辑的字符串。 */
function toEditableString(value: unknown): string {
  if (value === null || value === undefined) return '';
  if (typeof value === 'string') return value;
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  if (Array.isArray(value)) return value.map((item) => String(item)).join(',');
  return JSON.stringify(value);
}

/** 逐项配置的分区：这些分区的正文来自 config.specs。 */
const PREFIX_SECTIONS = new Set<SettingsSection>(['general', 'balancer', 'remote', 'memory']);

interface BasicSettingsPanelProps {
  /** 是否打开。 */
  open: boolean;
  /** 关闭。 */
  onClose: () => void;
  /** 打开时定位到的分区。 */
  initialSection?: SettingsSection;
  /**
   * 有一次配置真的落盘。
   *
   * 输入坞的模型与思考强度读的是同一份配置，因此这里每写成功一次就要求外层复读，
   * 而不是等到关闭设置面板才刷新：面板收起之前那次写入在会话视图里也算既成事实，
   * 拖到关闭再刷新会让「停用供应商之后选择器还列着它」的窗口一直开着。
   */
  onConfigChanged?: () => void;
}

/** 设置分区目录（只含标识与文案）：命令面板直接读这一份，不再维护第二份分区名册。 */
export const SETTINGS_SECTION_LABELS: readonly { id: SettingsSection; label: string }[] =
  SECTIONS.map((spec) => ({ id: spec.id, label: spec.label }));

export const BasicSettingsPanel: React.FC<BasicSettingsPanelProps> = ({
  open,
  onClose,
  initialSection = 'general',
  onConfigChanged,
}) => {
  const [config, setConfig] = useState<ConfigReadResult | null>(null);
  const [section, setSection] = useState<SettingsSection>('general');
  const [loading, setLoading] = useState(false);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [actionSlot, setActionSlot] = useState<HTMLElement | null>(null);
  const [statusSlot, setStatusSlot] = useState<HTMLElement | null>(null);
  const scrollRef = useRef<HTMLDivElement>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setConfig(await ipc.readConfig());
      setError(null);
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '读取配置失败');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (open) void load();
  }, [open, load]);

  // 打开时按调用方要求定位分区，从状态入口进来会直接落在系统信息。
  useEffect(() => {
    if (open) setSection(initialSection);
  }, [open, initialSection]);

  // 切分区回到顶部：从长分区切到短分区时，沿用旧滚动位置会先看到一片空白。
  useEffect(() => {
    scrollRef.current?.scrollTo({ top: 0 });
  }, [section]);

  const spec = SECTIONS.find((item) => item.id === section) ?? SECTIONS[0];

  /** 当前分区对应的配置键。 */
  const fields = useMemo(() => {
    if (config === null) return [];
    return config.specs.filter((item) =>
      spec.prefixes.some((prefix) => item.key.startsWith(prefix)),
    );
  }, [config, spec]);

  /** 支持向量检索的模型；向量模型键只能从中选择。 */
  const embeddingModelNames = useMemo(
    () =>
      selectableEmbeddingModels(config?.models ?? [], config?.providers ?? null)
        .map((model) => model.name),
    [config],
  );
  const modelNames = useMemo(
    () =>
      selectableChatModels(config?.models ?? [], config?.providers ?? null)
        .map((model) => model.name),
    [config],
  );

  /** 单项立即生效：写入成功后重读，保证界面永远显示磁盘真值。 */
  const applyValue = async (key: string, value: string) => {
    setBusyKey(key);
    setError(null);
    try {
      await ipc.applyConfigValues({ [key]: value });
      /* 先告诉外层「配置变了」，再复读本面板：本面板这次复读失败不该拖住输入坞的刷新。 */
      onConfigChanged?.();
      await load();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '写入配置失败');
    } finally {
      setBusyKey(null);
    }
  };

  /*
   * 用量看板与模型定价比其余分区宽：一张时序图或一张价格表挤在 720px 里读不出信息，
   * 因此这两个分区铺满正文列并铺下沉底板；表单分区仍收在 720px 的内容列里。
   * 面板本身只有一套尺寸，切换分区不会让窗口左右跳。
   */
  const dashboard = section === 'usage' || section === 'pricing';
  /** 只写一件东西的分区：正文给满高度，编辑器因此能吃掉余下的空白。 */
  /*
   * 只有「行为」这一屏是纯文档编辑：正文给满高度，编辑框才能吃掉余下的空白。
   * 人设页在编辑器之上还有状态面板与音色，整页必须保持可滚动，因此不走这一档。
   */
  const fillSection = section === 'agents';
  /*
   * 关于页没有表单列：整块内容在正文区里居中，而不是缩在左侧 720px 里。
   * 连接分区同理：它是一屏卡片清单加一组读数，收在 720px 表单列里会把档案卡挤成单列。
   */
  const wideContent =
    dashboard ||
    section === 'connection' ||
    section === 'about' ||
    section === 'soul' ||
    section === 'agents';
  const needsConfig = PREFIX_SECTIONS.has(section) || section === 'models';

  const configBody = needsConfig && config === null;

  const prefixedFields = (
    <HairlineStack>
      {fields.map((item) => (
        <ConfigFieldRow
          key={item.key}
          spec={item}
          value={toEditableString(config?.flat_values[item.key])}
          modelNames={modelNames}
          embeddingModelNames={embeddingModelNames}
          busy={busyKey !== null}
          onChange={(next) => void applyValue(item.key, next)}
        />
      ))}
    </HairlineStack>
  );

  return (
    <Modal
      open={open}
      onClose={onClose}
      title="设置"
      variant="headless"
      panelClassName="w-full max-w-[960px] h-[calc(100vh-64px)] max-h-[720px]"
    >
      {/* 二级分区导航 */}
      <nav
        aria-label="设置分区"
        className="w-[184px] shrink-0 p-2 space-y-0.5 bg-surface-sunken overflow-y-auto scroll-visible hairline-r border-border-hairline"
      >
        {SECTIONS.map((item) => {
          const Icon = item.icon;
          const active = item.id === section;
          return (
            <button
              key={item.id}
              type="button"
              aria-current={active ? 'page' : undefined}
              onClick={() => setSection(item.id)}
              className={`w-full flex items-center gap-2.5 h-8 px-2.5 rounded-sm text-left transition-colors duration-100 ${
                active
                  ? 'bg-surface shadow-lift hairline border-border text-text-primary font-medium'
                  : 'text-text-secondary hover:text-text-primary hover:bg-hover'
              }`}
            >
              <Icon size={15} className="shrink-0" />
              <Text size="row" truncate className="min-w-0">
                {item.label}
              </Text>
            </button>
          );
        })}
      </nav>

      {/* 正文：顶部固定分区头（含对称动作与关闭按钮）+ 中部全高度对称滚动区 + 底部固定状态行 */}
      <div className="flex-1 min-w-0 min-h-0 flex flex-col bg-surface">
        <header className="shrink-0 px-6 pt-3.5 pb-3 bg-surface hairline-b border-border-hairline">
          <div className="flex items-center justify-between gap-4">
            <Text size="base" strong truncate className="min-w-0">
              {spec.label}
            </Text>
            <div className="shrink-0 flex items-center gap-2">
              <HeaderDocumentAction section={section} />
              <div ref={setActionSlot} className="flex items-center gap-2" />
              <IconButton label="关闭" onClick={onClose} className="ml-1">
                <CloseIcon size={14} />
              </IconButton>
            </div>
          </div>
          <div className="mt-0.5 flex items-center justify-between gap-3">
            <Text tone="secondary" size="xs" className="min-w-0">
              {spec.description}
            </Text>
            <div ref={setStatusSlot} className="shrink-0 flex items-center gap-2" />
          </div>
        </header>

        <div
          ref={scrollRef}
          className={`flex-1 min-h-0 scroll-visible ${
            fillSection ? 'overflow-clip' : 'overflow-y-auto'
          } ${
            dashboard ? 'bg-surface-sunken' : 'bg-surface'
          }`}
        >
          <div
            className={`${
              wideContent ? 'max-w-none' : 'max-w-[720px]'
            } ${
              fillSection ? 'flex h-full min-h-0 flex-col' : 'min-h-full flex flex-col'
            } px-6 py-4`}
          >
            {error !== null && (
              <div className="mb-3">
                <Banner
                  tone="danger"
                  icon={<AlertCircleIcon size={13} />}
                  title={`配置操作失败：${error}`}
                  action={
                    <Button variant="ghost" size="sm" onClick={() => setError(null)}>
                      知道了
                    </Button>
                  }
                />
              </div>
            )}

            <div className="flex-1 flex flex-col">
              <SettingsHeaderProvider actionSlot={actionSlot} statusSlot={statusSlot}>
                {configBody ? (
                  loading ? (
                    <LoadingState label="正在读取配置" />
                  ) : (
                    <EmptyState
                      title="无法读取配置"
                      description={error ?? '配置暂时不可用，请稍后重试'}
                    />
                  )
                ) : (
                  <>
                    {section === 'models' && config !== null && (
                      <ModelsSettings
                        providers={config.providers}
                        models={config.models}
                        protocols={config.provider_protocols}
                        wireTransports={config.provider_wire_transports}
                        onChanged={() => {
                          void load();
                          onConfigChanged?.();
                        }}
                      />
                    )}

                    {section === 'connection' && <ConnectionSettings />}

                    {section === 'voice' && <VoiceSettings onChanged={onConfigChanged} />}

                    {section === 'mcp' && <McpSettings />}

                    {section === 'skills' && <SkillsSettings />}

                      {section === 'soul' && (
                        <div className="space-y-3">
                          <PersonaStatusPanel />
                          <DocumentEditor
                            documentId="soul"
                            placeholder="写下 Axon 的人设与长期偏好"
                          />
                        </div>
                      )}

                    {section === 'agents' && (
                      <DocumentEditor
                        documentId="agents"
                        placeholder="写下必须遵守的行为约束与工程规范"
                      />
                    )}

                    {section === 'system' && <SystemSettings />}

                    {section === 'usage' && <UsageStatistics />}

                    {section === 'pricing' && <PricingSettings />}

                    {section === 'about' && <SystemInfoSettings />}

                    {PREFIX_SECTIONS.has(section) && (
                      <>
                        {fields.length === 0 ? (
                          <EmptyState
                            title="该分区下没有可配置项"
                            description="配置文件里没有与这个分区匹配的键"
                          />
                        ) : (
                          prefixedFields
                        )}
                      </>
                    )}
                  </>
                )}
              </SettingsHeaderProvider>
            </div>
          </div>
        </div>

        {/* 底部状态行：与内容无关，永远停在面板底部；没有状态文案时整条不出现。 */}
        {spec.footer.length > 0 && (
          <footer className="shrink-0 h-8 px-6 flex items-center bg-surface hairline-t border-border-hairline">
            <Text tone="tertiary" size="xs" className="min-w-0 truncate">
              {spec.footer}
            </Text>
          </footer>
        )}
      </div>
    </Modal>
  );
};
