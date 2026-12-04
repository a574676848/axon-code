import React, { useState } from 'react';
import { retryProbe, setSessionSecret } from '@axon/ui-core/connectionState';
import type { ConnectionSnapshot } from '@axon/ui-core/connectionTypes';
import { Button, Input } from '@axon/ui-core/components/ui/controls';
import { Chip, Panel, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import { GlobeIcon, KeyIcon, RefreshIcon } from '@axon/ui-core/icons';

export interface MobileOfflinePanelProps {
  /** 当前主机连接快照。 */
  snapshot: ConnectionSnapshot;
  /** 是否正在探测主机。 */
  busy: boolean;
  /** 打开新增/配对主机向导。 */
  onOpenConnect: () => void;
}

/** 移动端未连接时的主机重连与会话密钥补录卡片。 */
export const MobileOfflinePanel: React.FC<MobileOfflinePanelProps> = ({
  snapshot,
  busy,
  onOpenConnect,
}) => {
  const [sessionSecretInput, setSessionSecretInput] = useState('');
  const health = snapshot.health;
  const needsSessionSecret = health.dot === 'warning' && health.label.includes('凭据');

  const handleSubmitSecret = async (): Promise<void> => {
    if (sessionSecretInput.trim().length === 0) return;
    await setSessionSecret(sessionSecretInput);
    setSessionSecretInput('');
    await retryProbe();
  };

  return (
    <div className="flex-1 min-h-0 overflow-y-auto px-3.5 py-4">
      <Panel clip className="mx-auto max-w-xl p-4 space-y-3">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-2 min-w-0">
            <StateDot state={busy ? 'ongoing' : health.dot} />
            <Text size="sm" strong>
              {health.label}
            </Text>
          </div>
          <Chip>{snapshot.mode}</Chip>
        </div>
        <Text tone="secondary" size="xs" className="block">
          {health.detail}
        </Text>
        {needsSessionSecret && (
          <div className="space-y-2 pt-1">
            <Input
              type="password"
              icon={<KeyIcon size={14} />}
              value={sessionSecretInput}
              onChange={(event) => setSessionSecretInput(event.target.value)}
              placeholder="重新输入本次会话有效密钥"
              className="min-h-[48px]"
            />
            <Button
              variant="primary"
              size="md"
              className="min-h-[48px] w-full mobile-pressable"
              disabled={sessionSecretInput.trim().length === 0}
              onClick={() => void handleSubmitSecret()}
            >
              写入会话密钥并重连
            </Button>
          </div>
        )}
        <div className="flex flex-wrap gap-2">
          <Button
            variant="outline"
            size="md"
            className="min-h-[48px] flex-1 mobile-pressable"
            disabled={busy}
            onClick={() => void retryProbe()}
          >
            <RefreshIcon size={14} />
            重新探测
          </Button>
          <Button
            variant="primary"
            size="md"
            className="min-h-[48px] flex-1 mobile-pressable"
            onClick={onOpenConnect}
          >
            <GlobeIcon size={14} />
            配置或更换主机
          </Button>
        </div>
      </Panel>
    </div>
  );
};
