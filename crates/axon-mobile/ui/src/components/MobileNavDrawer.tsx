import React, { useRef, useState } from 'react';
import type { ProfileView } from '@axon/ui-core/connectionTypes';
import * as ipc from '@axon/ui-core/ipc';
import type { SessionItem, ThemeId, WorkspaceItem } from '@axon/ui-core/types';
import { Button, IconButton, Input } from '@axon/ui-core/components/ui/controls';
import { Banner, Chip, ListRow, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import { MobileBottomSheet } from './MobileBottomSheet';
import { triggerHaptic } from '../layout/nativeBridge';
import {
  AlertCircleIcon,
  ArchiveIcon,
  AxonLogo,
  ChartIcon,
  ChecklistIcon,
  CloseIcon,
  DatabaseIcon,
  EditIcon,
  FolderIcon,
  IconNewChat,
  MoreIcon,
  PinIcon,
  PinFillIcon,
  PlusIcon,
} from '@axon/ui-core/icons';

export type MobileNavSection = 'chat' | 'goals' | 'memory' | 'usage';

export interface MobileNavDrawerProps {
  profiles: ProfileView[];
  activeProfileId: string | null;
  switchingId: string | null;
  onSwitchProfile: (profileId: string) => void;
  onOpenConnect: () => void;
  section: MobileNavSection;
  onSelectSection: (section: MobileNavSection) => void;
  workspaces: WorkspaceItem[];
  selectedSessionId: string | null;
  onSelectSession: (workspace: WorkspaceItem, session: SessionItem) => void;
  onWorkspacesUpdated: (workspaces: WorkspaceItem[]) => void;
  theme: ThemeId;
  onToggleTheme: () => void;
  notificationsEnabled: boolean;
  onToggleNotifications: () => void;
  onCloseDrawer?: () => void;
}

const SECTION_ITEMS: Array<{ id: MobileNavSection; label: string; icon: React.ReactNode }> = [
  { id: 'chat', label: '对话', icon: <IconNewChat size={15} /> },
  { id: 'goals', label: '目标', icon: <ChecklistIcon size={15} /> },
  { id: 'memory', label: '记忆', icon: <DatabaseIcon size={15} /> },
  { id: 'usage', label: '用量', icon: <ChartIcon size={15} /> },
];

export const MobileNavDrawer: React.FC<MobileNavDrawerProps> = ({
  profiles,
  activeProfileId,
  switchingId,
  onSwitchProfile,
  onOpenConnect,
  section,
  onSelectSection,
  workspaces,
  selectedSessionId,
  onSelectSession,
  onWorkspacesUpdated,
  theme,
  onToggleTheme,
  notificationsEnabled,
  onToggleNotifications,
  onCloseDrawer,
}) => {
  const [actionTarget, setActionTarget] = useState<{ ws: WorkspaceItem; session: SessionItem } | null>(null);
  const [renameText, setRenameText] = useState('');
  const [busyAction, setBusyAction] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const longPressTimerRef = useRef<number | null>(null);

  const clearLongPress = (): void => {
    if (longPressTimerRef.current !== null) {
      window.clearTimeout(longPressTimerRef.current);
      longPressTimerRef.current = null;
    }
  };

  const openSessionSheet = (ws: WorkspaceItem, session: SessionItem): void => {
    triggerHaptic('long_press');
    setActionError(null);
    setRenameText(session.title);
    setActionTarget({ ws, session });
  };

  const handleNewDraft = async (workspaceId: string): Promise<void> => {
    setActionError(null);
    setBusyAction(true);
    try {
      const updated = await ipc.createSessionDraft(workspaceId);
      onWorkspacesUpdated(updated);
      const nextWs = updated.find((w) => w.id === workspaceId);
      const newest = nextWs?.sessions.find((s) => s.draft) ?? nextWs?.sessions[0];
      if (nextWs !== undefined && newest !== undefined) {
        onSelectSession(nextWs, newest);
      }
      onCloseDrawer?.();
    } catch (caught: unknown) {
      setActionError(caught instanceof Error ? caught.message : '新建会话草稿失败');
    } finally {
      setBusyAction(false);
    }
  };

  const handleRename = async (): Promise<void> => {
    if (actionTarget === null) return;
    const trimmed = renameText.trim();
    if (trimmed.length === 0) return;
    setBusyAction(true);
    setActionError(null);
    try {
      const updated = await ipc.renameSession(actionTarget.session.id, trimmed);
      onWorkspacesUpdated(updated);
      setActionTarget(null);
    } catch (caught: unknown) {
      setActionError(caught instanceof Error ? caught.message : '重命名失败');
    } finally {
      setBusyAction(false);
    }
  };

  const handleTogglePin = async (): Promise<void> => {
    if (actionTarget === null) return;
    setBusyAction(true);
    setActionError(null);
    try {
      const updated = await ipc.setSessionPinned(actionTarget.session.id, !actionTarget.session.pinned);
      onWorkspacesUpdated(updated);
      setActionTarget(null);
    } catch (caught: unknown) {
      setActionError(caught instanceof Error ? caught.message : '更新置顶状态失败');
    } finally {
      setBusyAction(false);
    }
  };

  const handleArchive = async (): Promise<void> => {
    if (actionTarget === null) return;
    setBusyAction(true);
    setActionError(null);
    try {
      const updated = await ipc.setSessionArchived(actionTarget.session.id, true);
      onWorkspacesUpdated(updated);
      setActionTarget(null);
    } catch (caught: unknown) {
      setActionError(caught instanceof Error ? caught.message : '归档失败');
    } finally {
      setBusyAction(false);
    }
  };

  return (
    <div className="h-full flex flex-col bg-sidebar">
      <div className="px-3.5 py-3 hairline-b border-border-hairline flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 min-w-0">
          <AxonLogo size={20} className="shrink-0" />
          <Text size="sm" strong className="truncate">
            Axon 移动工作台
          </Text>
        </div>
        {onCloseDrawer !== undefined && (
          <IconButton label="关闭导航抽屉" className="min-w-[44px] min-h-[44px]" onClick={onCloseDrawer}>
            <CloseIcon size={16} />
          </IconButton>
        )}
      </div>

      <div className="flex-1 min-h-0 overflow-y-auto scroll-visible px-2.5 py-2.5 space-y-4">
        <div className="space-y-1">
          {SECTION_ITEMS.map((item) => (
            <ListRow
              key={item.id}
              selected={section === item.id}
              className="min-h-[48px] mobile-pressable"
              onClick={() => {
                triggerHaptic('selection');
                onSelectSection(item.id);
                onCloseDrawer?.();
              }}
            >
              {item.icon}
              <Text size="sm" strong={section === item.id}>
                {item.label}
              </Text>
            </ListRow>
          ))}
        </div>

        <div className="space-y-1.5">
          <div className="px-2 flex items-center justify-between">
            <Text tone="tertiary" size="micro">
              远端主机 ({profiles.length})
            </Text>
            <Button variant="ghost" size="sm" className="min-h-[44px]" onClick={onOpenConnect}>
              <PlusIcon size={14} />
              新增主机
            </Button>
          </div>
          {profiles.map((profile) => {
            const active = activeProfileId === profile.id;
            return (
              <ListRow
                key={profile.id}
                selected={active}
                className={`min-h-[44px] ${switchingId === profile.id ? 'opacity-60' : ''}`}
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
        </div>

        {workspaces.map((ws) => {
          const visibleSessions = ws.sessions.filter((item) => !item.archived);
          return (
            <div key={ws.id} className="space-y-1">
              <div className="px-2 flex items-center justify-between gap-2">
                <div className="flex items-center gap-1.5 min-w-0">
                  <FolderIcon size={14} />
                  <Text tone="tertiary" size="micro" className="truncate">
                    {ws.name}
                  </Text>
                </div>
                <IconButton
                  label={`在 ${ws.name} 新建会话`}
                  className="min-w-[44px] min-h-[44px]"
                  disabled={busyAction}
                  onClick={() => void handleNewDraft(ws.id)}
                >
                  <PlusIcon size={14} />
                </IconButton>
              </div>
              {visibleSessions.map((session) => (
                <div
                  key={session.id}
                  className="flex items-center gap-1"
                  onPointerDown={() => {
                    clearLongPress();
                    longPressTimerRef.current = window.setTimeout(
                      () => openSessionSheet(ws, session),
                      500,
                    );
                  }}
                  onPointerUp={clearLongPress}
                  onPointerCancel={clearLongPress}
                >
                  <ListRow
                    selected={selectedSessionId === session.id}
                    className="flex-1 min-w-0 min-h-[44px]"
                    onClick={() => {
                      onSelectSession(ws, session);
                      onSelectSection('chat');
                      onCloseDrawer?.();
                    }}
                  >
                    <StateDot state={session.running ? 'ongoing' : 'idle'} />
                    <Text size="sm" className="flex-1 min-w-0 truncate">
                      {session.title}
                    </Text>
                    {session.pinned && <PinFillIcon size={12} />}
                  </ListRow>
                  <IconButton
                    label={`管理会话 ${session.title}`}
                    className="min-w-[44px] min-h-[44px] shrink-0"
                    onClick={() => openSessionSheet(ws, session)}
                  >
                    <MoreIcon size={14} />
                  </IconButton>
                </div>
              ))}
            </div>
          );
        })}
      </div>

      <div className="p-2.5 hairline-t border-border-hairline flex items-center gap-2">
        <Button variant="outline" size="sm" className="flex-1 min-h-[44px]" onClick={onToggleTheme}>
          {theme === 'paper' ? '切至黑曜石' : '切至纸白'}
        </Button>
        <Button
          variant={notificationsEnabled ? 'primary' : 'outline'}
          size="sm"
          className="flex-1 min-h-[44px]"
          onClick={onToggleNotifications}
        >
          {notificationsEnabled ? '提醒已开启' : '提醒已静音'}
        </Button>
      </div>

      <MobileBottomSheet
        open={actionTarget !== null}
        onClose={() => setActionTarget(null)}
        title={actionTarget?.session.title ?? '会话操作'}
      >
        {actionError !== null && (
          <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={actionError} />
        )}
        <div className="space-y-3 pb-2">
          <div className="flex items-center gap-2">
            <Input
              value={renameText}
              onChange={(event) => setRenameText(event.target.value)}
              placeholder="输入新的会话标题"
              className="flex-1 min-h-[48px]"
            />
            <Button
              variant="primary"
              size="md"
              className="min-h-[48px] mobile-pressable"
              disabled={busyAction || renameText.trim().length === 0}
              onClick={() => void handleRename()}
            >
              <EditIcon size={14} />
              重命名
            </Button>
          </div>
          <Button
            variant="outline"
            size="md"
            className="w-full min-h-[48px] mobile-pressable"
            disabled={busyAction}
            onClick={() => void handleTogglePin()}
          >
            <PinIcon size={14} />
            {actionTarget?.session.pinned ? '取消置顶' : '置顶会话'}
          </Button>
          <Button
            variant="danger"
            size="md"
            className="w-full min-h-[48px] mobile-pressable"
            disabled={busyAction}
            onClick={() => void handleArchive()}
          >
            <ArchiveIcon size={14} />
            归档此会话
          </Button>
        </div>
      </MobileBottomSheet>
    </div>
  );
};
