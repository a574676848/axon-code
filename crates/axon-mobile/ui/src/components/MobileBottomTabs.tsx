import React from 'react';
import {
  ChartIcon,
  ChecklistIcon,
  DatabaseIcon,
  IconNewChat,
} from '@axon/ui-core/icons';
import { triggerHaptic } from '../layout/nativeBridge';
import type { MobileNavSection } from './MobileNavDrawer';

export interface MobileBottomTabsProps {
  section: MobileNavSection;
  onSelectSection: (section: MobileNavSection) => void;
}

const TABS: Array<{ id: MobileNavSection; label: string; icon: React.ReactNode }> = [
  { id: 'chat', label: '对话', icon: <IconNewChat size={17} /> },
  { id: 'goals', label: '目标', icon: <ChecklistIcon size={17} /> },
  { id: 'memory', label: '记忆', icon: <DatabaseIcon size={17} /> },
  { id: 'usage', label: '用量', icon: <ChartIcon size={17} /> },
];

/** 手机竖屏底部拇指导航栏：支持触觉反馈与胶囊高亮态。 */
export const MobileBottomTabs: React.FC<MobileBottomTabsProps> = ({ section, onSelectSection }) => (
  <nav
    aria-label="主功能导航"
    className="shrink-0 hairline-t border-border-hairline bg-canvas grid grid-cols-4 gap-1 px-2 py-1.5"
  >
    {TABS.map((tab) => {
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
              onSelectSection(tab.id);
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
);
