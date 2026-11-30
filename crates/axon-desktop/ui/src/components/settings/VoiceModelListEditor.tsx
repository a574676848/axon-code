import React, { useState } from 'react';
import { ChevronDownIcon, PlusIcon, TrashIcon } from '../../icons';
import type { VoiceModelInput } from '../../types';
import { Button, Input, NumberInput } from '../ui/controls';
import { Select } from '../ui/overlays';
import { Chip, EmptyState, FormField, Panel, SectionHeading, Text } from '../ui/surfaces';
import {
  EMPTY_VOICE_MODEL,
  voiceModelIdPlaceholder,
  voiceRoleBadge,
  voiceRoleOptions,
  voiceSpeakerPlaceholder,
} from './voiceOptions';

/*
 * 单个语音供应商名下的语音产品清单编辑器。
 *
 * 视觉骨架与 `ModelListEditor` 保持一致（SectionHeading + Panel clip + 发丝分隔行 +
 * 底部添加按钮）；不做产品预置，聚焦 ASR（语音识别）与 TTS（语音合成）核心参数，
 * 调度优先级与权重收入行内折叠高级区，降低配置成本。
 */

interface VoiceModelListEditorProps {
  /** 所在供应商协议，用于生成针对性的占位提示。 */
  protocol: string;
  /** 该供应商名下的语音产品草稿。 */
  models: VoiceModelInput[];
  /** 支持的语音能力角色权威列表。 */
  roles?: readonly string[];
  /** 是否禁用编辑。 */
  disabled?: boolean;
  /** 草稿变化回调。 */
  onChange: (models: VoiceModelInput[]) => void;
}

export const VoiceModelListEditor: React.FC<VoiceModelListEditorProps> = ({
  protocol,
  models,
  roles,
  disabled = false,
  onChange,
}) => {
  const [expandedAdvanced, setExpandedAdvanced] = useState<Record<number, boolean>>({});

  const patch = (index: number, next: Partial<VoiceModelInput>) => {
    onChange(models.map((model, at) => (at === index ? { ...model, ...next } : model)));
  };

  const toggleAdvanced = (index: number) => {
    setExpandedAdvanced((prev) => ({ ...prev, [index]: !prev[index] }));
  };

  return (
    <section className="space-y-2" aria-label="语音产品清单">
      <SectionHeading
        title="语音产品"
        description={`该供应商名下已配置 ${models.length} 条产品（ASR 识别 / TTS 合成）`}
      />

      <Panel clip>
        {models.length === 0 ? (
          <EmptyState
            title="尚未配置语音产品"
            description="点击下方「添加语音产品」按供应商文档填写 ASR 或 TTS 型号与参数"
          />
        ) : (
          <div className="divide-hairline divide-border-hairline">
            {models.map((model, index) => {
              const showAdvanced =
                expandedAdvanced[index] === true || model.priority !== 0 || model.weight !== 1;
              return (
                <div key={`voice-model-${index}`} className="px-3 py-3 space-y-2.5">
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex items-center gap-2 min-w-0">
                      <Text tone="secondary" size="xs" truncate className="min-w-0">
                        {model.name.length > 0
                          ? `产品 ${index + 1} · ${model.name}`
                          : `产品 ${index + 1}`}
                      </Text>
                      <Chip>{voiceRoleBadge(model.role)}</Chip>
                    </div>
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={disabled}
                      onClick={() => onChange(models.filter((_entry, at) => at !== index))}
                    >
                      <TrashIcon size={13} className="text-danger" />
                      <span className="text-danger">移除</span>
                    </Button>
                  </div>

                  <div className="grid grid-cols-2 gap-2">
                    <FormField label="能力类型">
                      <Select
                        label={`产品 ${index + 1} 能力类型`}
                        value={model.role}
                        disabled={disabled}
                        options={voiceRoleOptions(roles, model.role)}
                        onChange={(value) => patch(index, { role: value })}
                      />
                    </FormField>
                    <FormField label="名称">
                      <Input
                        value={model.name}
                        disabled={disabled}
                        placeholder="配置内唯一名称，如 doubao-tts"
                        onChange={(event) => patch(index, { name: event.target.value })}
                      />
                    </FormField>
                    <FormField label="产品 ID / Resource-Id" className="col-span-2">
                      <Input
                        value={model.id}
                        disabled={disabled}
                        placeholder={voiceModelIdPlaceholder(protocol, model.role)}
                        onChange={(event) => patch(index, { id: event.target.value })}
                      />
                    </FormField>

                    {model.role === 'tts' && (
                      <>
                        <FormField label="音色">
                          <Input
                            value={model.voice}
                            disabled={disabled}
                            placeholder={voiceSpeakerPlaceholder(protocol)}
                            onChange={(event) => patch(index, { voice: event.target.value })}
                          />
                        </FormField>
                        <FormField label="语速（-50 到 100）">
                          <NumberInput
                            label={`产品 ${index + 1} 语速`}
                            value={model.speechRate}
                            min={-50}
                            max={100}
                            step={5}
                            disabled={disabled}
                            onChange={(next) => patch(index, { speechRate: next })}
                          />
                        </FormField>
                      </>
                    )}
                  </div>

                  <div>
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={disabled}
                      onClick={() => toggleAdvanced(index)}
                    >
                      <ChevronDownIcon
                        size={12}
                        className={`transition-transform ${showAdvanced ? 'rotate-0' : '-rotate-90'}`}
                      />
                      高级调度参数
                    </Button>
                    {showAdvanced && (
                      <div className="mt-2 grid grid-cols-2 gap-2">
                        <FormField label="调度优先级">
                          <NumberInput
                            label={`产品 ${index + 1} 调度优先级`}
                            value={model.priority}
                            step={1}
                            disabled={disabled}
                            onChange={(next) => patch(index, { priority: next })}
                          />
                        </FormField>
                        <FormField label="调度权重">
                          <NumberInput
                            label={`产品 ${index + 1} 调度权重`}
                            value={model.weight}
                            min={1}
                            step={1}
                            disabled={disabled}
                            onChange={(next) => patch(index, { weight: next })}
                          />
                        </FormField>
                      </div>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </Panel>

      <Button
        variant="outline"
        size="sm"
        disabled={disabled}
        onClick={() => onChange([...models, { ...EMPTY_VOICE_MODEL }])}
      >
        <PlusIcon size={13} />
        添加语音产品
      </Button>
    </section>
  );
};
