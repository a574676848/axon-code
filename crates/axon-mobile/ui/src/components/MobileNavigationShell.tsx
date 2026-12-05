import React from 'react';
import type { ConnectionSnapshot } from '@axon/ui-core/connectionTypes';
import type { SessionSelection } from '@axon/ui-core/conversation/useConversation';
import type { SessionItem, WorkspaceItem } from '@axon/ui-core/types';
import { SessionSearchModal } from '@axon/ui-core/components/SessionSearchModal';
import { Button, IconButton } from '@axon/ui-core/components/ui/controls';
import { Text } from '@axon/ui-core/components/ui/surfaces';
import { ClockIcon, IconPanelLeft, PlusIcon, SettingsIcon } from '@axon/ui-core/icons';
import { triggerHaptic } from '../layout/nativeBridge';
import { MobileHostSheet } from './MobileHostSheet';
import { MobileUpdateHint } from './MobileUpdateHint';
import {
  MobileNavDrawer,
  type MobileNavDrawerProps,
  type MobileNavSection,
} from './MobileNavDrawer';

export interface MobileMediumRailProps {
  onToggleDrawer: () => void;
  onOpenConnect: () => void;
  onSelectSection: (section: MobileNavSection) => void;
}

/** 中屏窄图标轨：收窄导航占位并保留高频入口。 */
export const MobileMediumRail: React.FC<MobileMediumRailProps> = ({
  onToggleDrawer,
  onOpenConnect,
  onSelectSection,
}) => (
  <aside className="w-14 shrink-0 h-full bg-sidebar hairline-r border-border-hairline flex flex-col items-center py-2.5 gap-2">
    <IconButton
      label="展开导航抽屉"
      className="min-w-[44px] min-h-[44px] mobile-pressable"
      onClick={() => {
        triggerHaptic('selection');
        onToggleDrawer();
      }}
    >
      <IconPanelLeft size={18} />
    </IconButton>
    <IconButton
      label="新增远端主机"
      className="min-w-[44px] min-h-[44px] mobile-pressable"
      onClick={onOpenConnect}
    >
      <PlusIcon size={18} />
    </IconButton>
    <IconButton
      label="自动化任务"
      className="min-w-[44px] min-h-[44px] mobile-pressable"
      onClick={() => onSelectSection('automation')}
    >
      <ClockIcon size={18} />
    </IconButton>
    <div className="mt-auto flex flex-col items-center gap-2">
      <MobileUpdateHint compact />
      <IconButton
        label="设置"
        className="min-w-[44px] min-h-[44px] mobile-pressable"
        onClick={() => onSelectSection('settings')}
      >
        <SettingsIcon size={18} />
      </IconButton>
    </div>
  </aside>
);

export interface MobileDrawerOverlayProps {
  open: boolean;
  onClose: () => void;
  drawerProps: MobileNavDrawerProps;
}

/** 小屏与中屏滑出式导航抽屉与遮罩。 */
export const MobileDrawerOverlay: React.FC<MobileDrawerOverlayProps> = ({
  open,
  onClose,
  drawerProps,
}) => (
  <div
    aria-hidden={!open}
    className={`fixed inset-0 z-40 flex ${open ? '' : 'pointer-events-none'}`}
  >
    <div
      className={`mobile-backdrop fixed inset-0 bg-scrim ${open ? 'opacity-100' : 'opacity-0'}`}
      onClick={onClose}
      aria-hidden="true"
    />
    <aside
      style={{
        paddingTop: 'var(--safe-top)',
        paddingBottom: 'var(--safe-bottom)',
      }}
      className={`mobile-drawer-panel relative z-10 w-[290px] max-w-[85vw] h-full bg-sidebar shadow-panel ${
        open ? 'translate-x-0' : '-translate-x-full'
      }`}
    >
      <MobileNavDrawer {...drawerProps} onCloseDrawer={onClose} />
    </aside>
  </div>
);

export interface DeepLinkTargetDto {
  sessionId: string;
}

export interface SharedPayloadDto {
  kind: string;
  text?: string | null;
  name?: string | null;
  dataBase64?: string | null;
}

export interface LocalNoticePayload {
  title: string;
  body: string;
  sessionId: string;
}

export const MOBILE_SECTION_TITLE: Record<Exclude<MobileNavSection, 'chat'>, string> = {
  automation: '自动化任务',
  goals: '目标看板',
  memory: '长期记忆',
  usage: '用量统计',
  settings: '设置',
};

export const selectionOf = (ws: WorkspaceItem, session: SessionItem): SessionSelection => ({
  workspaceId: ws.id,
  workspacePath: ws.path,
  sessionId: session.id,
  destination: session.destination,
  title: session.title,
  channel: session.channel,
  pending: session.pending,
  draft: session.draft,
});

export const findSessionIn = (
  workspaces: WorkspaceItem[],
  sessionId: string,
): { ws: WorkspaceItem; session: SessionItem } | null => {
  for (const ws of workspaces) {
    const found = ws.sessions.find((item) => item.id === sessionId);
    if (found !== undefined) return { ws, session: found };
  }
  return null;
};

export const MobileLocalNoticeBanner: React.FC<{
  notice: LocalNoticePayload;
  onOpenSession: (sessionId: string) => void;
  onDismiss: () => void;
}> = ({ notice, onOpenSession, onDismiss }) => (
  <div className="flex items-center justify-between gap-2 px-3 py-2 rounded-lg bg-surface hairline border-border-hairline">
    <button
      type="button"
      className="flex-1 min-w-0 text-left min-h-[44px] mobile-pressable"
      onClick={() => {
        const sid = notice.sessionId;
        onDismiss();
        if (sid.trim().length > 0) onOpenSession(sid.trim());
      }}
    >
      <Text size="xs" strong className="block truncate">
        {notice.title}
      </Text>
      <Text tone="secondary" size="micro" className="block truncate">
        {notice.body}
      </Text>
    </button>
    <Button variant="ghost" size="sm" className="min-h-[44px]" onClick={onDismiss}>
      关闭
    </Button>
  </div>
);

export interface MobileWorkspaceOverlaysProps {
  hostSheetOpen: boolean;
  onCloseHostSheet: () => void;
  snapshot: ConnectionSnapshot | null;
  busy: boolean;
  switchingId: string | null;
  onRetryProbe: () => void;
  onSwitchProfile: (profileId: string) => void;
  onOpenConnect: () => void;
  searchOpen: boolean;
  onCloseSearch: () => void;
  workspaces: WorkspaceItem[];
  selectedSessionId: string | null;
  onSelectSession: (ws: WorkspaceItem, session: SessionItem) => void;
  onCreateNew: () => void;
}

/** 移动端主机档案底部表单与全局会话搜索弹窗组合。 */
export const MobileWorkspaceOverlays: React.FC<MobileWorkspaceOverlaysProps> = ({
  hostSheetOpen,
  onCloseHostSheet,
  snapshot,
  busy,
  switchingId,
  onRetryProbe,
  onSwitchProfile,
  onOpenConnect,
  searchOpen,
  onCloseSearch,
  workspaces,
  selectedSessionId,
  onSelectSession,
  onCreateNew,
}) => (
  <>
    <MobileHostSheet
      open={hostSheetOpen}
      onClose={onCloseHostSheet}
      snapshot={snapshot}
      busy={busy}
      switchingId={switchingId}
      onRetryProbe={onRetryProbe}
      onSwitchProfile={onSwitchProfile}
      onOpenConnect={onOpenConnect}
    />
    <SessionSearchModal
      open={searchOpen}
      onClose={onCloseSearch}
      workspaces={workspaces}
      selectedSessionId={selectedSessionId}
      onSelectSession={onSelectSession}
      onCreateNew={onCreateNew}
    />
  </>
);
