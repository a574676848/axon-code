import React from 'react';
import { IconButton } from '@axon/ui-core/components/ui/controls';
import { StateDot, Text, type StateDotState } from '@axon/ui-core/components/ui/surfaces';
import {
  AgentIcon,
  ChecklistIcon,
  ChevronLeftIcon,
  IconNewChat,
  IconPanelLeft,
  RefreshIcon,
} from '@axon/ui-core/icons';
import type { MobileWindowClass } from '../layout/windowClass';
import { triggerHaptic } from '../layout/nativeBridge';

export interface MobileTopBarProps {
  windowClass: MobileWindowClass;
  hasBack: boolean;
  onBack: () => void;
  onToggleNav: () => void;
  title: string;
  statusDot: StateDotState;
  onOpenHostSheet: () => void;
  showChatActions: boolean;
  inSessionDetail: boolean;
  goalCount: number;
  subagentCount: number;
  refreshBusy: boolean;
  onCreateDraft: () => void;
  onOpenGoals: () => void;
  onOpenSubagents: () => void;
  onRefresh: () => void;
}

/** 移动端唯一 52px 原生顶部应用栏：避免多层叠放顶栏。 */
export const MobileTopBar: React.FC<MobileTopBarProps> = ({
  windowClass,
  hasBack,
  onBack,
  onToggleNav,
  title,
  statusDot,
  onOpenHostSheet,
  showChatActions,
  inSessionDetail,
  goalCount,
  subagentCount,
  refreshBusy,
  onCreateDraft,
  onOpenGoals,
  onOpenSubagents,
  onRefresh,
}) => (
  <header className="shrink-0 h-[52px] px-2.5 hairline-b border-border-hairline bg-canvas flex items-center justify-between gap-2">
    <div className="flex items-center gap-1 min-w-0 flex-1">
      {hasBack ? (
        <IconButton
          label="返回上一条会话"
          className="min-w-[44px] min-h-[44px] shrink-0 mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            onBack();
          }}
        >
          <ChevronLeftIcon size={19} />
        </IconButton>
      ) : (
        windowClass !== 'medium' && (
          <IconButton
            label="切换工作区导航"
            className="min-w-[44px] min-h-[44px] shrink-0 mobile-pressable"
            onClick={() => {
              triggerHaptic('selection');
              onToggleNav();
            }}
          >
            <IconPanelLeft size={18} />
          </IconButton>
        )
      )}

      <button
        type="button"
        className="flex items-center gap-2 min-w-0 flex-1 text-left min-h-[44px] px-1 rounded-lg mobile-pressable"
        onClick={() => {
          triggerHaptic('selection');
          onOpenHostSheet();
        }}
      >
        <StateDot state={statusDot} />
        <Text size="sm" strong className="min-w-0 flex-1 truncate">
          {title}
        </Text>
      </button>
    </div>

    <div className="flex items-center gap-0.5 shrink-0">
      {showChatActions ? (
        <>
          <IconButton
            label="新建会话"
            className="min-w-[44px] min-h-[44px] mobile-pressable"
            onClick={onCreateDraft}
          >
            <IconNewChat size={18} />
          </IconButton>
          {inSessionDetail && goalCount > 0 && (
            <IconButton
              label="目标"
              className="relative min-w-[44px] min-h-[44px] mobile-pressable"
              onClick={() => {
                triggerHaptic('selection');
                onOpenGoals();
              }}
            >
              <ChecklistIcon size={18} />
              <span className="absolute top-1.5 right-1.5 min-w-[16px] h-4 px-1 rounded-full bg-primary text-white text-[10px] leading-4 text-center tabular-nums">
                {goalCount}
              </span>
            </IconButton>
          )}
          {inSessionDetail && subagentCount > 0 && (
            <IconButton
              label="子代理"
              className="relative min-w-[44px] min-h-[44px] mobile-pressable"
              onClick={() => {
                triggerHaptic('selection');
                onOpenSubagents();
              }}
            >
              <AgentIcon size={18} />
              <span className="absolute top-1.5 right-1.5 min-w-[16px] h-4 px-1 rounded-full bg-primary text-white text-[10px] leading-4 text-center tabular-nums">
                {subagentCount}
              </span>
            </IconButton>
          )}
        </>
      ) : (
        <IconButton
          label="重新探测与刷新"
          disabled={refreshBusy}
          className="min-w-[44px] min-h-[44px] mobile-pressable"
          onClick={() => {
            triggerHaptic('selection');
            onRefresh();
          }}
        >
          <RefreshIcon size={17} />
        </IconButton>
      )}
    </div>
  </header>
);
