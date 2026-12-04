import React from 'react';
import { CheckIcon } from '../../icons';
import type { ThemeId } from '../../types';
import { Text } from '../ui/surfaces';

/** 主题选择卡：缩略图使用 design tokens 描述「纸白 / 黑曜石」工作台形态。 */
const THEME_CARDS: ReadonlyArray<{
  value: ThemeId;
  label: string;
  subtitle: string;
  sidebar: string;
  canvas: string;
  card: string;
  accent: string;
}> = [
  {
    value: 'paper',
    label: '纸白',
    subtitle: '清透纯净亮白',
    sidebar: 'bg-swatch-paper-sidebar',
    canvas: 'bg-swatch-paper-canvas',
    card: 'bg-swatch-paper-card',
    accent: 'bg-swatch-paper-accent',
  },
  {
    value: 'obsidian',
    label: '黑曜石',
    subtitle: '深邃钨钢暗色',
    sidebar: 'bg-swatch-obsidian-sidebar',
    canvas: 'bg-swatch-obsidian-canvas',
    card: 'bg-swatch-obsidian-card',
    accent: 'bg-swatch-obsidian-accent',
  },
];

export interface ThemeCardPickerProps {
  /** 当前主题；尚未加载完成时传 null。 */
  value: ThemeId | null;
  /** 选择新主题回调。 */
  onChange: (next: ThemeId) => void;
  /** 卡片布局：desktop 固定 124px 横排，mobile 双列自适应。 */
  layout?: 'compact' | 'grid';
}

/** 纸白 / 黑曜石缩略预览选择器，桌面端与移动端共用。 */
export const ThemeCardPicker: React.FC<ThemeCardPickerProps> = ({
  value,
  onChange,
  layout = 'compact',
}) => (
  <div
    role="radiogroup"
    aria-label="界面主题"
    className={layout === 'grid' ? 'grid grid-cols-2 gap-3 w-full' : 'flex shrink-0 gap-2'}
  >
    {THEME_CARDS.map((item) => {
      const active = value === item.value;
      return (
        <button
          key={item.value}
          type="button"
          role="radio"
          aria-checked={active}
          disabled={value === null}
          onClick={() => onChange(item.value)}
          className={`${
            layout === 'grid' ? 'w-full p-2 rounded-lg' : 'w-[124px] p-1.5 rounded-md'
          } border text-left transition-colors duration-100 disabled:cursor-not-allowed disabled:opacity-50 ${
            active
              ? 'border-primary bg-hover/60 shadow-lift'
              : 'border-border hover:border-border-strong'
          }`}
        >
          <span
            className={`relative flex ${
              layout === 'grid' ? 'h-16' : 'h-12'
            } overflow-hidden rounded-xs p-1 gap-1 hairline border-border-hairline ${item.sidebar}`}
          >
            <span className="w-4 h-full flex flex-col gap-1 pt-0.5 pl-0.5">
              <span className={`w-2.5 h-1.5 rounded-[1px] ${item.card}`} />
              <span className="w-2.5 h-1 rounded-[1px] opacity-40 bg-current" />
            </span>
            <span
              className={`relative flex-1 h-full rounded-[3px] overflow-hidden ${item.canvas}`}
            >
              <span
                className={`absolute left-1.5 right-1.5 top-1.5 h-2 rounded-[1.5px] ${item.card}`}
              />
              <span
                className={`absolute left-1.5 right-1.5 bottom-1.5 h-2.5 rounded-[2px] flex items-center justify-end pr-0.5 ${item.card}`}
              >
                <span className={`w-1.5 h-1.5 rounded-full ${item.accent}`} />
              </span>
            </span>
          </span>
          <span className="mt-1.5 flex items-center gap-1 px-0.5">
            <span className="min-w-0 flex-1">
              <Text size="xs" strong={active} truncate className="block">
                {item.label}
              </Text>
              {layout === 'grid' && (
                <Text tone="tertiary" size="micro" truncate className="block">
                  {item.subtitle}
                </Text>
              )}
            </span>
            <span
              className={`ml-auto shrink-0 grid h-4 w-4 place-items-center rounded-full ${
                active ? 'bg-primary text-white' : 'border border-border-strong'
              }`}
            >
              {active && <CheckIcon size={9} />}
            </span>
          </span>
        </button>
      );
    })}
  </div>
);
