import React from 'react';
import { useReducedMotion } from 'motion/react';
import { MicrophoneIcon } from '../../icons';
import { formatHoldRemaining } from '../../speech/spaceHold';

/*
 * Space 长按 3 秒蓄力反馈：
 * 1. `VoiceHoldProgress`：贴住输入坞内卡顶部边缘的 2.5px 精密进度轨，
 *    全程只推 transform(scaleX) 与 opacity，松手未满 3 秒以 160ms 平滑退回；
 * 2. `VoiceHoldPrompt`：与声学舞台同槽位的蓄力提示带，给出清晰文案、松手取消提示与倒计时，
 *    蓄满 3 秒无缝接管为声学舞台。
 */

/** 未到点松手后，进度退回与淡出共用的时长。 */
const RETREAT_MS = 160;

export interface VoiceHoldProgressProps {
  /** 长按进度，0 到 1；0 表示未在长按。 */
  progress: number;
  /** 是否正在通过长按关闭活跃语音；为真时改用中性/琥珀收口语气。 */
  closing?: boolean;
}

export const VoiceHoldProgress: React.FC<VoiceHoldProgressProps> = ({
  progress,
  closing = false,
}) => {
  const reducedMotion = Boolean(useReducedMotion());
  const fill = Number.isFinite(progress) ? Math.min(1, Math.max(0, progress)) : 0;
  const [visible, setVisible] = React.useState(fill > 0);
  const retreatTimer = React.useRef<number | null>(null);

  React.useEffect(() => {
    if (retreatTimer.current !== null) {
      window.clearTimeout(retreatTimer.current);
      retreatTimer.current = null;
    }
    if (fill > 0) {
      setVisible(true);
      return undefined;
    }
    const delay = reducedMotion ? 0 : RETREAT_MS;
    retreatTimer.current = window.setTimeout(() => {
      retreatTimer.current = null;
      setVisible(false);
    }, delay);
    return undefined;
  }, [fill, reducedMotion]);

  React.useEffect(
    () => () => {
      if (retreatTimer.current !== null) window.clearTimeout(retreatTimer.current);
    },
    [],
  );

  const trackTone = closing ? 'bg-gold-soft' : 'bg-focus-soft';
  const barTone = closing ? 'bg-gold' : 'bg-focus';

  return (
    <span
      aria-hidden="true"
      data-voice-hold-progress={visible ? (fill > 0 ? 'hold' : 'retreat') : 'idle'}
      className={`pointer-events-none absolute inset-x-0 top-0 z-10 h-[2.5px] overflow-hidden ${trackTone} transition-opacity ${
        visible ? 'opacity-100' : 'opacity-0'
      }`}
      style={{ transitionDuration: reducedMotion ? '0ms' : '100ms' }}
    >
      <span
        className={`block h-full w-full origin-left rounded-r-full ${barTone}`}
        style={{
          transform: `scaleX(${fill})`,
          transition: reducedMotion
            ? 'none'
            : fill > 0
              ? 'none'
              : `transform ${RETREAT_MS}ms ease-out`,
        }}
      />
    </span>
  );
};

export interface VoiceHoldPromptProps {
  /** 长按进度，0 到 1；为 0 时不渲染。 */
  progress: number;
  /** 是否正在关闭活跃语音。 */
  closing?: boolean;
}

/** 坞内顶部蓄力提示行：明确告诉用户「按住空格 3 秒」已经被识别并正在倒计时。 */
export const VoiceHoldPrompt: React.FC<VoiceHoldPromptProps> = ({ progress, closing = false }) => {
  const reducedMotion = Boolean(useReducedMotion());
  const fill = Number.isFinite(progress) ? Math.min(1, Math.max(0, progress)) : 0;
  if (fill <= 0) return null;

  const badgeTone = closing ? 'bg-gold-soft text-gold-ink' : 'bg-focus-soft text-text-link';
  const countTone = closing ? 'bg-gold-soft text-gold-ink' : 'bg-focus-soft text-text-link';
  const badgeScale = reducedMotion ? 1 : 1 + fill * 0.08;

  return (
    <div
      role="status"
      aria-live="polite"
      data-voice-hold-prompt={closing ? 'closing' : 'waking'}
      className="popover-up-in flex min-w-0 items-center gap-2.5 bg-surface-sunken/45 px-3.5 py-2 hairline-b border-border-hairline"
    >
      <span
        aria-hidden="true"
        className={`flex h-7 w-7 shrink-0 items-center justify-center rounded-full ${badgeTone}`}
        style={{ transform: `scale(${badgeScale.toFixed(3)})` }}
      >
        <MicrophoneIcon size={14} />
      </span>
      <div className="min-w-0 flex-1 flex items-baseline gap-2">
        <span className="truncate text-row font-medium text-text-primary">
          {closing ? '继续按住空格结束语音' : '继续按住空格唤醒连续语音'}
        </span>
        <span className="shrink-0 text-meta text-text-tertiary">松手取消</span>
      </div>
      <span
        className={`shrink-0 rounded-full px-2 py-0.5 font-mono text-micro font-medium tabular-nums ${countTone}`}
      >
        {formatHoldRemaining(fill)}
      </span>
    </div>
  );
};
