import React, { useState } from 'react';
import { deleteProfile } from '@axon/ui-core/connectionState';
import type { ProfileView } from '@axon/ui-core/connectionTypes';
import { Button, IconButton } from '@axon/ui-core/components/ui/controls';
import { Banner, Chip, ListRow, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import { AlertCircleIcon, TrashIcon } from '@axon/ui-core/icons';
import { MobileBottomSheet } from './MobileBottomSheet';
import { triggerHaptic } from '../layout/nativeBridge';

export interface MobileProfileListProps {
  /** 全部已配置远端主机档案。 */
  profiles: ProfileView[];
  /** 当前生效档案 ID。 */
  activeProfileId: string | null;
  /** 正在切换中的档案 ID。 */
  switchingId: string | null;
  /** 点击切换档案回调。 */
  onSwitch: (profileId: string) => void;
  /** 紧凑模式（侧栏抽屉内使用）。 */
  compact?: boolean;
}

/** 远端连接档案共用列表：统一承载切换、当前状态标识与非生效档案的安全删除确认。 */
export const MobileProfileList: React.FC<MobileProfileListProps> = ({
  profiles,
  activeProfileId,
  switchingId,
  onSwitch,
  compact = false,
}) => {
  const [confirmTarget, setConfirmTarget] = useState<ProfileView | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);

  const handleConfirmDelete = async (): Promise<void> => {
    if (confirmTarget === null) return;
    setDeleting(true);
    setDeleteError(null);
    triggerHaptic('confirm');
    try {
      await deleteProfile(confirmTarget.id);
      setConfirmTarget(null);
    } catch (caught: unknown) {
      setDeleteError(caught instanceof Error ? caught.message : '删除连接档案失败');
    } finally {
      setDeleting(false);
    }
  };

  return (
    <>
      <div className={compact ? 'space-y-1' : 'divide-y divide-border-hairline'}>
        {profiles.map((profile) => {
          const active = activeProfileId === profile.id;
          return (
            <div key={profile.id} className="flex items-center gap-1">
              <ListRow
                selected={active}
                className={`flex-1 min-w-0 ${compact ? 'min-h-[44px]' : 'min-h-[48px]'} mobile-pressable ${
                  switchingId === profile.id ? 'opacity-60' : ''
                }`}
                onClick={() => {
                  if (switchingId !== profile.id) onSwitch(profile.id);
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
              {!active && (
                <IconButton
                  label={`删除连接档案 ${profile.label}`}
                  className="min-w-[44px] min-h-[44px] shrink-0 text-text-tertiary hover:text-danger mobile-pressable"
                  onClick={() => {
                    triggerHaptic('selection');
                    setDeleteError(null);
                    setConfirmTarget(profile);
                  }}
                >
                  <TrashIcon size={15} />
                </IconButton>
              )}
            </div>
          );
        })}
      </div>

      <MobileBottomSheet
        open={confirmTarget !== null}
        onClose={() => {
          if (!deleting) setConfirmTarget(null);
        }}
        title="确认删除连接档案"
      >
        <div className="space-y-3 pb-2">
          {deleteError !== null && (
            <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={deleteError} />
          )}
          {confirmTarget !== null && (
            <div className="space-y-1.5">
              <Text size="sm" className="block">
                确定删除远端主机档案「{confirmTarget.label}」吗？删除后本地将移除该档案及已保存的访问密钥，不可恢复。
              </Text>
              <Text tone="tertiary" size="xs" className="block break-all">
                地址：{confirmTarget.endpoint}
              </Text>
            </div>
          )}
          <div className="flex items-center gap-2 pt-1">
            <Button
              variant="outline"
              size="md"
              className="flex-1 min-h-[48px] mobile-pressable"
              disabled={deleting}
              onClick={() => setConfirmTarget(null)}
            >
              取消
            </Button>
            <Button
              variant="danger"
              size="md"
              className="flex-1 min-h-[48px] mobile-pressable"
              disabled={deleting}
              onClick={() => void handleConfirmDelete()}
            >
              <TrashIcon size={14} />
              {deleting ? '正在删除' : '确认删除'}
            </Button>
          </div>
        </div>
      </MobileBottomSheet>
    </>
  );
};
