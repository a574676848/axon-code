import React from 'react';
import type { ConnectionSnapshot } from '@axon/ui-core/connectionTypes';
import { Button, IconButton } from '@axon/ui-core/components/ui/controls';
import { Chip, ListRow, Panel, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import { GlobeIcon, RefreshIcon } from '@axon/ui-core/icons';
import { MobileBottomSheet } from './MobileBottomSheet';

export interface MobileHostSheetProps {
  open: boolean;
  onClose: () => void;
  snapshot: ConnectionSnapshot | null;
  busy: boolean;
  switchingId: string | null;
  onRetryProbe: () => void;
  onSwitchProfile: (profileId: string) => void;
  onOpenConnect: () => void;
}

/** 原生主机连接与快速切换底部表单。 */
export const MobileHostSheet: React.FC<MobileHostSheetProps> = ({
  open,
  onClose,
  snapshot,
  busy,
  switchingId,
  onRetryProbe,
  onSwitchProfile,
  onOpenConnect,
}) => {
  const health = snapshot?.health;
  const profiles = snapshot?.profiles ?? [];

  return (
    <MobileBottomSheet
      open={open}
      onClose={onClose}
      title="连接与主机管理"
      actions={
        <IconButton
          label="重新探测连接"
          disabled={busy}
          className="min-w-[44px] min-h-[44px]"
          onClick={onRetryProbe}
        >
          <RefreshIcon size={16} />
        </IconButton>
      }
    >
      <div className="space-y-3 pb-2">
        {snapshot !== null && health !== undefined && (
          <Panel clip className="p-3.5 space-y-2">
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-2 min-w-0">
                <StateDot state={busy ? 'ongoing' : health.dot} />
                <Text size="sm" strong className="truncate">
                  {snapshot.activeLabel}
                </Text>
              </div>
              <Chip>{snapshot.mode}</Chip>
            </div>
            <Text tone="secondary" size="xs" className="block">
              {health.detail}
            </Text>
          </Panel>
        )}

        {profiles.length > 0 && (
          <Panel clip>
            {profiles.map((profile) => {
              const active = snapshot?.activeId === profile.id;
              return (
                <ListRow
                  key={profile.id}
                  selected={active}
                  className={`min-h-[48px] mobile-pressable ${switchingId === profile.id ? 'opacity-60' : ''}`}
                  onClick={() => {
                    if (switchingId !== profile.id) onSwitchProfile(profile.id);
                  }}
                >
                  <StateDot state={active ? 'done' : 'idle'} />
                  <div className="flex-1 min-w-0">
                    <Text size="sm" strong={active} className="block truncate">
                      {profile.label}
                    </Text>
                    <Text tone="tertiary" size="micro" className="block truncate">
                      {profile.endpoint}
                    </Text>
                  </div>
                  {active && <Chip tone="accent">当前</Chip>}
                </ListRow>
              );
            })}
          </Panel>
        )}

        <Button
          variant="primary"
          size="md"
          className="w-full min-h-[48px] mobile-pressable"
          onClick={() => {
            onClose();
            onOpenConnect();
          }}
        >
          <GlobeIcon size={15} />
          新增或更换远端主机
        </Button>
      </div>
    </MobileBottomSheet>
  );
};
