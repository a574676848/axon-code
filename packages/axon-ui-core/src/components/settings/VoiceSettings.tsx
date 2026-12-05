import React, { useCallback, useEffect, useState } from 'react';
import { AlertCircleIcon, PlusIcon, TrashIcon } from '../../icons';
import * as ipc from '../../ipc';
import type { VoiceConfigDto } from '../../types';
import { Button } from '../ui/controls';
import { Select } from '../ui/overlays';
import {
  Banner,
  EmptyState,
  LoadingState,
  Panel,
  SectionHeading,
  Text,
} from '../ui/surfaces';
import { SettingsHeaderAction } from './SettingsHeaderSlot';
import { VoiceChannelProfileCard } from './VoiceChannelProfileCard';
import { VoiceInputSettings } from './VoiceInputSettings';
import {
  findOrphanVoiceModels,
  stripAllOrphanVoiceModels,
  voiceFrontModelOptions,
} from './voiceOptions';

/*
 * 设置 › 语音：视觉与交互对齐 `ModelsSettings`（模型设置页）。
 *
 * 顶栏右端挂「添加供应商」按钮；正文上方放输入设备面板，下方逐张列出语音供应商卡片，
 * 点「编辑」在同一张卡片内就地展开供应商连接参数与它名下的 ASR / TTS 产品清单，
 * 保存时整卡原子落盘；增删改完成后自动重新读取磁盘真值，不放多余的「重新读取」按钮。
 */

export interface VoiceSettingsProps {
  /** 写入成功后的外层刷新回调。 */
  onChanged?: () => void;
  /** 窄屏：收起说明文字，标签与控件上下堆叠，控件占满整行。 */
  compact?: boolean;
}

export const VoiceSettings: React.FC<VoiceSettingsProps> = ({ onChanged, compact = false }) => {
  const [config, setConfig] = useState<VoiceConfigDto | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [openName, setOpenName] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [orphanBusy, setOrphanBusy] = useState(false);
  const [frontBusy, setFrontBusy] = useState(false);
  const [revision, setRevision] = useState(0);

  const load = useCallback(async () => {
    try {
      setConfig(await ipc.readVoiceConfig());
      setError(null);
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '读取语音配置失败');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const handleChanged = useCallback(() => {
    setRevision((current) => current + 1);
    void load();
    onChanged?.();
  }, [load, onChanged]);

  /** 脏配置里的悬空产品清理入口：正常路径不会产生悬空引用。 */
  const removeOrphan = async (name: string, channelName: string) => {
    if (config === null) return;
    setOrphanBusy(true);
    setError(null);
    try {
      await ipc.applyVoiceConfig({
        frontModel: config.frontModel ?? null,
        channels: config.channels,
        models: config.models.filter(
          (model) => !(model.name === name && model.channel === channelName),
        ),
      });
      handleChanged();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '移除悬空语音产品失败');
    } finally {
      setOrphanBusy(false);
    }
  };

  /** 一次性清理全部悬空产品，避免多个孤儿逐个删除时被整段配置校验拦回。 */
  const removeAllOrphans = async () => {
    if (config === null) return;
    setOrphanBusy(true);
    setError(null);
    try {
      await ipc.applyVoiceConfig({
        frontModel: config.frontModel ?? null,
        channels: config.channels,
        models: stripAllOrphanVoiceModels(config.channels, config.models),
      });
      handleChanged();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '清理全部悬空语音产品失败');
    } finally {
      setOrphanBusy(false);
    }
  };

  /** 切换双脑前台快答模型（留空自动回退 default_model）。 */
  const handleFrontModelChange = async (next: string) => {
    if (config === null) return;
    setFrontBusy(true);
    setError(null);
    try {
      await ipc.applyVoiceConfig({
        frontModel: next.trim().length > 0 ? next.trim() : null,
        channels: config.channels,
        models: config.models,
      });
      handleChanged();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '保存语音前台模型失败');
    } finally {
      setFrontBusy(false);
    }
  };

  if (config === null) {
    return (
      <div className="space-y-3">
        {error !== null && (
          <Banner tone="danger" icon={<AlertCircleIcon size={13} />} title={error} />
        )}
        {loading ? (
          <LoadingState label="正在读取语音配置" />
        ) : (
          <EmptyState
            title="无法读取语音配置"
            description={error ?? '配置暂时不可用，请确认后台服务已启动'}
          />
        )}
      </div>
    );
  }

  const modelsOf = (channelName: string) =>
    config.models.filter((model) => model.channel === channelName);

  const orphans = findOrphanVoiceModels(config.channels, config.models);
  const frontSelection = voiceFrontModelOptions(
    config.frontModel,
    config.textModels,
    config.defaultModel,
  );
  const frontValue = (config.frontModel ?? '').trim();

  return (
    <div className="space-y-4">
      <SettingsHeaderAction>
        <Button
          variant="outline"
          size="sm"
          disabled={creating}
          onClick={() => {
            setOpenName(null);
            setCreating(true);
          }}
        >
          <PlusIcon size={13} />
          添加供应商
        </Button>
      </SettingsHeaderAction>

      {error !== null && (
        <Banner
          tone="danger"
          icon={<AlertCircleIcon size={13} />}
          title={error}
          action={
            <Button variant="ghost" size="sm" onClick={() => setError(null)}>
              知道了
            </Button>
          }
        />
      )}

      <VoiceInputSettings compact={compact} refreshKey={revision} />

      <Panel
        className={
          compact
            ? 'px-3.5 py-3 flex flex-col gap-2.5'
            : 'px-3.5 py-3 flex items-center justify-between gap-4'
        }
      >
        <div className="min-w-0 space-y-0.5">
          <Text size="sm" strong className="block whitespace-nowrap">
            前台模型
          </Text>
          {!compact && (
            <Text size="xs" tone="secondary" className="block">
              {frontSelection.staleCurrent
                ? '当前值不在可用清单里（供应商已停用或模型已删除）'
                : '语音快答与调度模型，留空跟随默认模型'}
            </Text>
          )}
          {compact && frontSelection.staleCurrent && (
            <Text size="xs" tone="danger" className="block">
              当前值不在可用清单里（供应商已停用或模型已删除）
            </Text>
          )}
        </div>
        <Select
          label="前台模型"
          value={frontValue}
          options={frontSelection.options}
          disabled={frontBusy}
          className={compact ? 'w-full' : 'w-64 shrink-0'}
          onChange={(next) => void handleFrontModelChange(next)}
        />
      </Panel>

      <div className="space-y-2">
        {creating && (
          <VoiceChannelProfileCard
            channel={null}
            models={[]}
            otherChannelNames={config.channels.map((item) => item.name)}
            otherModelNames={config.models.map((item) => item.name)}
            open
            protocols={config.protocols}
            roles={config.roles}
            onToggle={() => undefined}
            onChanged={handleChanged}
            onCancelCreate={() => setCreating(false)}
          />
        )}

        {config.channels.length === 0 && !creating ? (
          <EmptyState
            title="尚未配置语音供应商"
            description="点击右上角「添加供应商」配置 ASR 与 TTS 产品"
          />
        ) : (
          config.channels.map((channel) => {
            const owned = modelsOf(channel.name);
            return (
              <VoiceChannelProfileCard
                key={channel.name}
                channel={channel}
                models={owned}
                otherChannelNames={config.channels
                  .filter((item) => item.name !== channel.name)
                  .map((item) => item.name)}
                otherModelNames={config.models
                  .filter((item) => item.channel !== channel.name)
                  .map((item) => item.name)}
                open={openName === channel.name}
                protocols={config.protocols}
                roles={config.roles}
                onToggle={() => {
                  setCreating(false);
                  setOpenName((current) => (current === channel.name ? null : channel.name));
                }}
                onChanged={handleChanged}
                onCancelCreate={() => undefined}
              />
            );
          })
        )}
      </div>

      {orphans.length > 0 && (
        <section className="space-y-2">
          <div className="flex items-center justify-between gap-3">
            <SectionHeading
              title="悬空语音产品"
              description={
                orphans.length > 1
                  ? '关联供应商已不存在；存在多项时请点击「清理全部」一次性移除'
                  : '关联供应商已不存在，可按需移除'
              }
            />
            {orphans.length > 1 && (
              <Button
                variant="outline"
                size="sm"
                disabled={orphanBusy}
                onClick={() => void removeAllOrphans()}
              >
                <TrashIcon size={13} className="text-danger" />
                <span className="text-danger">清理全部</span>
              </Button>
            )}
          </div>
          <Panel clip>
            <div className="divide-hairline divide-border-hairline">
              {orphans.map((model, index) => (
                <div
                  key={`orphan-${model.name}-${index}`}
                  className="px-3 py-2 flex items-center justify-between gap-2"
                >
                  <Text size="xs" truncate className="min-w-0">
                    {model.name.length > 0 ? model.name : '未命名产品'} · 引用{' '}
                    {model.channel.length > 0 ? model.channel : '空'}
                  </Text>
                  {orphans.length === 1 && (
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={orphanBusy}
                      onClick={() => void removeOrphan(model.name, model.channel)}
                    >
                      <TrashIcon size={13} className="text-danger" />
                      <span className="text-danger">移除</span>
                    </Button>
                  )}
                </div>
              ))}
            </div>
          </Panel>
        </section>
      )}
    </div>
  );
};
