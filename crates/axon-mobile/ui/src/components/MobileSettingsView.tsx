import React, { useState } from 'react';
import type { ConnectionSnapshot } from '@axon/ui-core/connectionTypes';
import type { SettingsSection, ThemeId } from '@axon/ui-core/types';
import { SETTINGS_SECTIONS } from '@axon/ui-core/components/settings/settingsSections';
import { ChevronRightIcon } from '@axon/ui-core/icons';
import { HairlineStack, ListRow, Text } from '@axon/ui-core/components/ui/surfaces';
import { triggerHaptic } from '../layout/nativeBridge';
import { MobileSettingsDetail } from './MobileSettingsDetail';

export interface MobileSettingsViewProps {
  /** 写入远端配置后通知对话输入坞刷新模型与推理选项。 */
  onConfigChanged?: () => void;
  /** 当前主机连接快照。 */
  snapshot: ConnectionSnapshot | null;
  /** 打开主机切换弹出面板。 */
  onOpenHostSheet: () => void;
  /** 打开新增或配对主机页面。 */
  onOpenConnect: () => void;
  /** 当前界面主题。 */
  theme: ThemeId;
  /** 切换主题回调。 */
  onToggleTheme: () => void;
  /** 系统通知开关状态。 */
  notificationsEnabled: boolean;
  /** 切换系统通知开关。 */
  onToggleNotifications: () => void;
}

const SECTION_GROUPS: ReadonlyArray<{ title: string; ids: ReadonlyArray<SettingsSection> }> = [
  { title: '连接与运行', ids: ['connection', 'general', 'models', 'pricing', 'voice'] },
  { title: '路由与能力', ids: ['balancer', 'remote', 'memory', 'mcp', 'skills'] },
  { title: '人设与行为', ids: ['soul', 'agents'] },
  { title: '统计与客户端', ids: ['usage', 'system', 'about'] },
];

/** 移动端全局设置页：对齐桌面端 15 个配置分区，列表直入二级详情页。 */
export const MobileSettingsView: React.FC<MobileSettingsViewProps> = ({
  onConfigChanged,
  snapshot,
  onOpenHostSheet,
  onOpenConnect,
  theme,
  onToggleTheme,
  notificationsEnabled,
  onToggleNotifications,
}) => {
  const [activeSection, setActiveSection] = useState<SettingsSection | null>(null);

  if (activeSection !== null) {
    return (
      <MobileSettingsDetail
        section={activeSection}
        onBack={() => setActiveSection(null)}
        onConfigChanged={onConfigChanged}
        snapshot={snapshot}
        onOpenHostSheet={onOpenHostSheet}
        onOpenConnect={onOpenConnect}
        theme={theme}
        onToggleTheme={onToggleTheme}
        notificationsEnabled={notificationsEnabled}
        onToggleNotifications={onToggleNotifications}
      />
    );
  }

  return (
    <div className="flex-1 min-h-0 overflow-y-auto px-3.5 py-4 space-y-5 bg-surface-sunken">
      {SECTION_GROUPS.map((group) => (
        <section key={group.title} className="space-y-2">
          <Text tone="tertiary" size="micro" className="block px-1 font-medium">
            {group.title}
          </Text>
          <HairlineStack className="bg-surface rounded-lg overflow-clip">
            {group.ids.map((id) => {
              const spec = SETTINGS_SECTIONS.find((item) => item.id === id);
              if (spec === undefined) return null;
              const Icon = spec.icon;
              return (
                <ListRow
                  key={spec.id}
                  onClick={() => {
                    triggerHaptic('selection');
                    setActiveSection(spec.id);
                  }}
                  className="min-h-[54px] px-3 py-2.5 gap-3 mobile-pressable"
                >
                  <Icon size={16} className="shrink-0 text-text-secondary" />
                  <div className="min-w-0 flex-1">
                    <Text size="sm" strong className="block truncate">
                      {spec.label}
                    </Text>
                    <Text tone="tertiary" size="micro" className="block truncate">
                      {spec.description}
                    </Text>
                  </div>
                  <ChevronRightIcon size={15} className="shrink-0 text-text-tertiary" />
                </ListRow>
              );
            })}
          </HairlineStack>
        </section>
      ))}
    </div>
  );
};
