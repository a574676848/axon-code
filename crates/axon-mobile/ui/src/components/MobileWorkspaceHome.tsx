import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import {
  latencyText,
  retryProbe,
  setSessionSecret,
  switchProfile,
  type ConnectionFact,
} from '@axon/ui-core/connectionState';
import type { SessionSelection } from '@axon/ui-core/conversation/useConversation';
import { useWorkspacesFeed } from '@axon/ui-core/useWorkspacesFeed';
import { goalSessionSelection } from '@axon/ui-core/sessionOpening';
import * as ipc from '@axon/ui-core/ipc';
import { applyTheme, currentTheme } from '@axon/ui-core/theme';
import type { SessionItem, ThemeId, WorkspaceItem } from '@axon/ui-core/types';
import { GoalsPage, type GoalSessionTarget } from '@axon/ui-core/components/goals/GoalsPage';
import { MemoryPage } from '@axon/ui-core/components/MemoryPage';
import { UsageStatistics } from '@axon/ui-core/components/usage/UsageStatistics';
import { Button, IconButton, Input } from '@axon/ui-core/components/ui/controls';
import { Banner, Chip, Panel, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import {
  AlertCircleIcon,
  ChartIcon,
  ChecklistIcon,
  DatabaseIcon,
  GlobeIcon,
  IconNewChat,
  IconPanelLeft,
  KeyIcon,
  PlusIcon,
  RefreshIcon,
} from '@axon/ui-core/icons';
import { registerBackHandler, syncSystemBars, triggerHaptic } from '../layout/nativeBridge';
import type { MobileWindowClass } from '../layout/windowClass';
import { useViewportInsets } from '../layout/useViewportInsets';
import { useMobileShortcuts } from '../layout/useMobileShortcuts';
import { MobileHostSheet } from './MobileHostSheet';
import { MobileConversationView, type MobileConversationMeta } from './MobileConversationView';
import { MobileNavDrawer, type MobileNavSection } from './MobileNavDrawer';
import { MobileTopBar } from './MobileTopBar';

export interface MobileWorkspaceHomeProps {
  /** 当前连接事实源。 */
  fact: ConnectionFact;
  /** 三档自适应布局分级。 */
  windowClass: MobileWindowClass;
  /** 切换到新增连接建档页面。 */
  onOpenConnect: () => void;
}

interface DeepLinkTargetDto {
  sessionId: string;
}

interface LocalNoticePayload {
  title: string;
  body: string;
  sessionId: string;
}

const SECTION_TITLE: Record<Exclude<MobileNavSection, 'chat'>, string> = {
  goals: '目标看板',
  memory: '长期记忆',
  usage: '用量统计',
};

const selectionOf = (ws: WorkspaceItem, session: SessionItem): SessionSelection => ({
  workspaceId: ws.id,
  workspacePath: ws.path,
  sessionId: session.id,
  destination: session.destination,
  title: session.title,
  channel: session.channel,
  pending: session.pending,
  draft: session.draft,
});

const findSessionIn = (
  workspaces: WorkspaceItem[],
  sessionId: string,
): { ws: WorkspaceItem; session: SessionItem } | null => {
  for (const ws of workspaces) {
    const found = ws.sessions.find((item) => item.id === sessionId);
    if (found !== undefined) return { ws, session: found };
  }
  return null;
};

/** 移动端原生体验主工作台（统一顶栏、边缘手势抽屉、原生底部表单与系统返回栈）。 */
export const MobileWorkspaceHome: React.FC<MobileWorkspaceHomeProps> = ({
  fact,
  windowClass,
  onOpenConnect,
}) => {
  const [section, setSection] = useState<MobileNavSection>('chat');
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [hostSheetOpen, setHostSheetOpen] = useState(false);
  const [subagentsOpen, setSubagentsOpen] = useState(false);
  const [railExpanded, setRailExpanded] = useState(windowClass === 'expanded');
  const [selection, setSelection] = useState<SessionSelection | null>(null);
  const [pendingDeepLinkSession, setPendingDeepLinkSession] = useState<string | null>(null);
  const [localNotice, setLocalNotice] = useState<LocalNoticePayload | null>(null);
  const [theme, setTheme] = useState<ThemeId>(() => currentTheme());
  const [notificationsEnabled, setNotificationsEnabled] = useState(true);
  const [sessionSecretInput, setSessionSecretInput] = useState('');
  const [switchingId, setSwitchingId] = useState<string | null>(null);
  const [configRevision, setConfigRevision] = useState(0);
  const [chatMeta, setChatMeta] = useState<MobileConversationMeta>({
    modelLabel: '',
    working: false,
    subagentCount: 0,
  });
  const swipeStartRef = useRef<{ x: number; y: number } | null>(null);

  const snapshot = fact.snapshot;
  const health = snapshot?.health;
  const isConnected = snapshot !== null && health?.dot === 'done';
  const needsSessionSecret =
    health !== undefined && health.dot === 'warning' && health.label.includes('凭据');

  const { keyboardInset, imeComposing } = useViewportInsets();
  const { workspaces, setWorkspaces, retry: retryWorkspaces } = useWorkspacesFeed({
    connected: () => isConnected,
    refreshOn: selection?.sessionId ?? snapshot?.activeId ?? '',
    intervalMs: isConnected ? 15000 : 0,
  });

  useEffect(() => {
    setRailExpanded(windowClass === 'expanded');
    if (windowClass === 'expanded') setDrawerOpen(false);
  }, [windowClass]);

  useEffect(() => {
    void ipc
      .desktopPreferences()
      .then((prefs) => {
        setTheme(prefs.theme);
        setNotificationsEnabled(prefs.notificationsEnabled);
        applyTheme(prefs.theme);
        syncSystemBars(prefs.theme === 'obsidian');
      })
      .catch(() => {
        syncSystemBars(currentTheme() === 'obsidian');
      });
  }, []);

  useEffect(() => {
    if (!drawerOpen) return;
    return registerBackHandler(() => {
      setDrawerOpen(false);
      return true;
    });
  }, [drawerOpen]);

  useEffect(() => {
    return registerBackHandler(() => {
      if (section === 'chat' && selection?.backTo !== undefined && selection.backTo !== null) {
        setSelection(selection.backTo);
        return true;
      }
      if (section !== 'chat') {
        setSection('chat');
        return true;
      }
      return false;
    });
  }, [section, selection]);

  const openSessionById = useCallback(
    (sessionId: string) => {
      const matched = findSessionIn(workspaces, sessionId);
      if (matched !== null) {
        setSelection(selectionOf(matched.ws, matched.session));
        setSection('chat');
        return;
      }
      setPendingDeepLinkSession(sessionId);
      const fallbackWs = workspaces[0];
      if (fallbackWs !== undefined) {
        setSelection({
          workspaceId: fallbackWs.id,
          workspacePath: fallbackWs.path,
          sessionId,
          destination: '',
          title: '远端会话',
          channel: 'mobile',
        });
        setSection('chat');
      }
    },
    [workspaces],
  );

  const consumeDeepLink = useCallback(() => {
    void invoke<DeepLinkTargetDto | null>('mobile_consume_deep_link')
      .then((target) => {
        if (target !== null && target.sessionId.trim().length > 0) {
          openSessionById(target.sessionId.trim());
        }
      })
      .catch(() => {});
  }, [openSessionById]);

  useEffect(() => {
    consumeDeepLink();
    const onVisibility = (): void => {
      if (document.visibilityState === 'visible') {
        consumeDeepLink();
        void retryWorkspaces();
      }
    };
    document.addEventListener('visibilitychange', onVisibility);
    return () => document.removeEventListener('visibilitychange', onVisibility);
  }, [consumeDeepLink, retryWorkspaces]);

  useEffect(() => {
    let active = true;
    let unlistenActivity: (() => void) | null = null;
    let unlistenNotice: (() => void) | null = null;
    void listen('axon://session-activity', () => void retryWorkspaces()).then((fn) => {
      if (active) unlistenActivity = fn;
      else fn();
    });
    void listen<LocalNoticePayload>('axon://local-notice', (event) => {
      setLocalNotice(event.payload);
    }).then((fn) => {
      if (active) unlistenNotice = fn;
      else fn();
    });
    return () => {
      active = false;
      unlistenActivity?.();
      unlistenNotice?.();
    };
  }, [retryWorkspaces]);

  useEffect(() => {
    if (pendingDeepLinkSession !== null) {
      const matched = findSessionIn(workspaces, pendingDeepLinkSession);
      if (matched !== null) {
        setSelection(selectionOf(matched.ws, matched.session));
        setSection('chat');
        setPendingDeepLinkSession(null);
        return;
      }
    }
    if (selection === null && workspaces.length > 0) {
      for (const ws of workspaces) {
        const firstActive = ws.sessions.find((item) => !item.archived);
        if (firstActive !== undefined) {
          setSelection(selectionOf(ws, firstActive));
          break;
        }
      }
    }
  }, [workspaces, selection, pendingDeepLinkSession]);

  useEffect(() => {
    void ipc
      .conversationSetActiveSession(selection?.sessionId ?? '', selection?.title ?? '')
      .catch(() => {});
  }, [selection]);

  const activeWorkspace = useMemo(() => {
    if (selection !== null) {
      return workspaces.find((ws) => ws.id === selection.workspaceId) ?? workspaces[0] ?? null;
    }
    return workspaces.find((ws) => ws.active) ?? workspaces[0] ?? null;
  }, [workspaces, selection]);

  const toggleTheme = useCallback(async () => {
    const next: ThemeId = theme === 'paper' ? 'obsidian' : 'paper';
    applyTheme(next);
    setTheme(next);
    syncSystemBars(next === 'obsidian');
    triggerHaptic('selection');
    try {
      await ipc.desktopSetTheme(next);
    } catch {
      // 允许本地即时生效。
    }
  }, [theme]);

  const toggleNotifications = useCallback(async () => {
    const next = !notificationsEnabled;
    setNotificationsEnabled(next);
    triggerHaptic('selection');
    try {
      const prefs = await ipc.desktopSetNotifications(next);
      setNotificationsEnabled(prefs.notificationsEnabled);
    } catch {
      setNotificationsEnabled(!next);
    }
  }, [notificationsEnabled]);

  const handleSwitchProfile = async (profileId: string): Promise<void> => {
    setSwitchingId(profileId);
    setSelection(null);
    triggerHaptic('selection');
    try {
      await switchProfile(profileId);
      setConfigRevision((value) => value + 1);
      setHostSheetOpen(false);
    } finally {
      setSwitchingId(null);
    }
  };

  const handleSubmitSecret = async (): Promise<void> => {
    if (snapshot?.activeId == null || sessionSecretInput.trim().length === 0) return;
    await setSessionSecret(sessionSecretInput);
    setSessionSecretInput('');
    await retryProbe();
  };

  const handleCreateDraft = useCallback(async () => {
    const targetWs = activeWorkspace ?? workspaces[0];
    if (targetWs === undefined) return;
    triggerHaptic('selection');
    const updated = await ipc.createSessionDraft(targetWs.id);
    setWorkspaces(updated);
    const nextWs = updated.find((item) => item.id === targetWs.id);
    const draft = nextWs?.sessions.find((item) => item.draft) ?? nextWs?.sessions[0];
    if (nextWs !== undefined && draft !== undefined) {
      setSelection(selectionOf(nextWs, draft));
      setSection('chat');
    }
  }, [activeWorkspace, workspaces, setWorkspaces]);

  useMobileShortcuts(imeComposing, (action) => {
    switch (action) {
      case 'new-draft':
        void handleCreateDraft();
        break;
      case 'toggle-nav':
        if (windowClass === 'expanded') setRailExpanded((value) => !value);
        else setDrawerOpen((value) => !value);
        break;
      case 'section-chat':
        setSection('chat');
        break;
      case 'section-goals':
        setSection('goals');
        break;
      case 'section-memory':
        setSection('memory');
        break;
      case 'section-usage':
        setSection('usage');
        break;
    }
  });

  const handleTouchStart = (event: React.TouchEvent<HTMLDivElement>): void => {
    const touch = event.touches[0];
    if (touch === undefined) return;
    if (!drawerOpen && windowClass !== 'expanded' && touch.clientX <= 28) {
      swipeStartRef.current = { x: touch.clientX, y: touch.clientY };
    } else if (drawerOpen) {
      swipeStartRef.current = { x: touch.clientX, y: touch.clientY };
    } else {
      swipeStartRef.current = null;
    }
  };

  const handleTouchEnd = (event: React.TouchEvent<HTMLDivElement>): void => {
    const start = swipeStartRef.current;
    swipeStartRef.current = null;
    const touch = event.changedTouches[0];
    if (start === null || touch === undefined) return;
    const dx = touch.clientX - start.x;
    const dy = touch.clientY - start.y;
    if (Math.abs(dx) <= Math.abs(dy) * 1.4) return;
    if (!drawerOpen && dx > 56) {
      triggerHaptic('selection');
      setDrawerOpen(true);
    } else if (drawerOpen && dx < -56) {
      triggerHaptic('selection');
      setDrawerOpen(false);
    }
  };

  const drawerProps = {
    profiles: snapshot?.profiles ?? [],
    activeProfileId: snapshot?.activeId ?? null,
    switchingId,
    onSwitchProfile: (id: string) => void handleSwitchProfile(id),
    onOpenConnect,
    section,
    onSelectSection: setSection,
    workspaces,
    selectedSessionId: selection?.sessionId ?? null,
    onSelectSession: (ws: WorkspaceItem, session: SessionItem) =>
      setSelection(selectionOf(ws, session)),
    onWorkspacesUpdated: setWorkspaces,
    theme,
    onToggleTheme: () => void toggleTheme(),
    notificationsEnabled,
    onToggleNotifications: () => void toggleNotifications(),
  };

  const latency = latencyText(snapshot?.latencyMs ?? null);
  const compactTabsVisible = windowClass === 'compact' && keyboardInset === 0;
  const headerTitle =
    section === 'chat'
      ? (selection?.title ?? activeWorkspace?.name ?? '新对话')
      : SECTION_TITLE[section];
  const headerSubtitle =
    section === 'chat' && isConnected && chatMeta.modelLabel.length > 0
      ? `${snapshot?.activeLabel ?? 'Axon'} · ${chatMeta.modelLabel}`
      : latency !== null
        ? `${snapshot?.activeLabel ?? '未连接'} · ${latency}`
        : `${snapshot?.activeLabel ?? '未连接'} · ${health?.label ?? '尚未探测'}`;
  const headerDot =
    fact.busy || (section === 'chat' && chatMeta.working) ? 'ongoing' : (health?.dot ?? 'idle');

  return (
    <div
      onTouchStart={handleTouchStart}
      onTouchEnd={handleTouchEnd}
      className="flex-1 min-h-0 h-full flex bg-sidebar relative overflow-clip"
      style={{
        paddingTop: 'var(--safe-top)',
        paddingBottom: 'var(--safe-bottom)',
        paddingLeft: 'var(--safe-left)',
        paddingRight: 'var(--safe-right)',
      }}
    >
      {windowClass === 'expanded' && railExpanded && (
        <aside className="w-[280px] shrink-0 h-full bg-sidebar hairline-r border-border-hairline">
          <MobileNavDrawer {...drawerProps} />
        </aside>
      )}

      {windowClass === 'medium' && (
        <aside className="w-14 shrink-0 h-full bg-sidebar hairline-r border-border-hairline flex flex-col items-center py-2.5 gap-2">
          <IconButton
            label="展开导航抽屉"
            className="min-w-[44px] min-h-[44px] mobile-pressable"
            onClick={() => {
              triggerHaptic('selection');
              setDrawerOpen((open) => !open);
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
        </aside>
      )}

      <main className="flex-1 min-w-0 min-h-0 flex flex-col bg-canvas">
        <MobileTopBar
          windowClass={windowClass}
          hasBack={section === 'chat' && selection?.backTo !== undefined && selection.backTo !== null}
          onBack={() => setSelection(selection?.backTo as SessionSelection)}
          onToggleNav={() => {
            if (windowClass === 'expanded') setRailExpanded((open) => !open);
            else setDrawerOpen(true);
          }}
          title={headerTitle}
          subtitle={headerSubtitle}
          statusDot={headerDot}
          onOpenHostSheet={() => setHostSheetOpen(true)}
          showChatActions={section === 'chat' && isConnected}
          subagentCount={chatMeta.subagentCount}
          refreshBusy={fact.busy}
          onCreateDraft={() => void handleCreateDraft()}
          onOpenSubagents={() => setSubagentsOpen(true)}
          onRefresh={() => {
            void retryProbe();
            void retryWorkspaces();
          }}
        />

        {(fact.error !== null || localNotice !== null) && (
          <div className="px-3.5 pt-2 space-y-2 shrink-0">
            {fact.error !== null && (
              <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={fact.error} />
            )}
            {localNotice !== null && (
              <div className="flex items-center justify-between gap-2 px-3 py-2 rounded-lg bg-surface hairline border-border-hairline">
                <button
                  type="button"
                  className="flex-1 min-w-0 text-left min-h-[44px] mobile-pressable"
                  onClick={() => {
                    const sid = localNotice.sessionId;
                    setLocalNotice(null);
                    if (sid.trim().length > 0) openSessionById(sid.trim());
                  }}
                >
                  <Text size="xs" strong className="block truncate">
                    {localNotice.title}
                  </Text>
                  <Text tone="secondary" size="micro" className="block truncate">
                    {localNotice.body}
                  </Text>
                </button>
                <Button
                  variant="ghost"
                  size="sm"
                  className="min-h-[44px]"
                  onClick={() => setLocalNotice(null)}
                >
                  关闭
                </Button>
              </div>
            )}
          </div>
        )}

        {!isConnected && snapshot !== null && health !== undefined && (
          <div className="flex-1 min-h-0 overflow-y-auto px-3.5 py-4">
            <Panel clip className="mx-auto max-w-xl p-4 space-y-3">
              <div className="flex items-center justify-between gap-2">
                <div className="flex items-center gap-2 min-w-0">
                  <StateDot state={fact.busy ? 'ongoing' : health.dot} />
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
                  disabled={fact.busy}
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
        )}

        {isConnected && (
          <div className="flex-1 min-h-0 flex flex-col">
            {section === 'chat' && (
              <MobileConversationView
                selection={selection}
                workspace={activeWorkspace}
                configRevision={configRevision}
                subagentsOpen={subagentsOpen}
                onCloseSubagents={() => setSubagentsOpen(false)}
                onMetaChange={setChatMeta}
                onSelectSession={(next) => {
                  setSelection(next);
                  setSection('chat');
                }}
              />
            )}
            {section === 'goals' && (
              <div className="mobile-board-host flex-1 min-h-0 overflow-y-auto">
                <GoalsPage
                  onOpenSession={(target: GoalSessionTarget) => {
                    setSelection(goalSessionSelection(target, selection));
                    setSection('chat');
                  }}
                />
              </div>
            )}
            {section === 'memory' && (
              <div className="mobile-board-host flex-1 min-h-0 overflow-y-auto">
                <MemoryPage connected={isConnected} />
              </div>
            )}
            {section === 'usage' && (
              <div className="mobile-board-host flex-1 min-h-0 overflow-y-auto">
                <UsageStatistics />
              </div>
            )}
          </div>
        )}

        {compactTabsVisible && (
          <nav
            aria-label="主功能导航"
            className="shrink-0 hairline-t border-border-hairline bg-canvas grid grid-cols-4 gap-1 px-2 py-1.5"
          >
            {[
              { id: 'chat' as const, label: '对话', icon: <IconNewChat size={17} /> },
              { id: 'goals' as const, label: '目标', icon: <ChecklistIcon size={17} /> },
              { id: 'memory' as const, label: '记忆', icon: <DatabaseIcon size={17} /> },
              { id: 'usage' as const, label: '用量', icon: <ChartIcon size={17} /> },
            ].map((tab) => {
              const active = section === tab.id;
              return (
                <button
                  key={tab.id}
                  type="button"
                  className={`mobile-pressable min-h-[46px] flex flex-col items-center justify-center gap-0.5 rounded-xl text-[11px] ${
                    active ? 'text-text-link font-medium' : 'text-text-secondary'
                  }`}
                  onClick={() => {
                    if (section !== tab.id) {
                      triggerHaptic('selection');
                      setSection(tab.id);
                    }
                  }}
                >
                  <span
                    className={`px-3.5 py-0.5 rounded-full inline-flex items-center justify-center ${
                      active ? 'bg-focus-soft' : ''
                    }`}
                  >
                    {tab.icon}
                  </span>
                  <span>{tab.label}</span>
                </button>
              );
            })}
          </nav>
        )}
      </main>

      {windowClass !== 'expanded' && (
        <div
          aria-hidden={!drawerOpen}
          className={`fixed inset-0 z-40 flex ${drawerOpen ? '' : 'pointer-events-none'}`}
        >
          <div
            className={`mobile-backdrop fixed inset-0 bg-scrim ${
              drawerOpen ? 'opacity-100' : 'opacity-0'
            }`}
            onClick={() => setDrawerOpen(false)}
            aria-hidden="true"
          />
          <aside
            className={`mobile-drawer-panel relative z-10 w-[290px] max-w-[85vw] h-full bg-sidebar shadow-panel ${
              drawerOpen ? 'translate-x-0' : '-translate-x-full'
            }`}
          >
            <MobileNavDrawer {...drawerProps} onCloseDrawer={() => setDrawerOpen(false)} />
          </aside>
        </div>
      )}

      <MobileHostSheet
        open={hostSheetOpen}
        onClose={() => setHostSheetOpen(false)}
        snapshot={snapshot}
        busy={fact.busy}
        switchingId={switchingId}
        onRetryProbe={() => void retryProbe()}
        onSwitchProfile={(id) => void handleSwitchProfile(id)}
        onOpenConnect={onOpenConnect}
      />
    </div>
  );
};
