/*
 * Space 长按唤醒的纯判定：全部防误触口径收在这里，界面只做接线。
 *
 * Space 是打字最常用键，因此在输入坞有草稿/附件、焦点在可编辑区或按钮、
 * 输入法组合态、带修饰键或按键重复时，一次 keydown 都不是唤醒起点。
 * 蓄力期间若按下任意其它键或焦点进入输入区即立即取消，松手不足 3 秒平滑退回。
 */

/** 唤醒或关闭连续语音需要按住的时长（毫秒）。 */
export const SPACE_HOLD_MS = 3_000;

/** 一次按键事件里判定所需的字段，抽象成接口便于单测与宿主解耦。 */
export interface SpaceKeyInput {
  code: string;
  repeat: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  isComposing: boolean;
  /** 是否已被别的捕获阶段监听消费。 */
  defaultPrevented?: boolean;
}

/** 输入坞上下文：决定是否允许把空格当成唤醒而不是打字。 */
export interface SpaceHoldContext {
  /** 输入坞是否有草稿或附件。 */
  hasDraft: boolean;
  /** 焦点是否在文本输入态或按钮上。 */
  focusedInText: boolean;
}

/** 这次 keydown 能否作为长按唤醒的起点。 */
export function canStartSpaceHold(key: SpaceKeyInput, ctx: SpaceHoldContext): boolean {
  return (
    key.code === 'Space' &&
    !key.repeat &&
    !key.ctrlKey &&
    !key.metaKey &&
    !key.altKey &&
    !key.shiftKey &&
    !key.isComposing &&
    key.defaultPrevented !== true &&
    !ctx.hasDraft &&
    !ctx.focusedInText
  );
}

/** 蓄力期间收到一次 keydown：非 Space 键立即取消，Space 重复键保留蓄力并继续拦截默认滚动。 */
export function isSpaceHoldCancelledByKey(key: Pick<SpaceKeyInput, 'code' | 'ctrlKey' | 'metaKey' | 'altKey'>): boolean {
  return key.code !== 'Space' || key.ctrlKey || key.metaKey || key.altKey;
}

/** 长按判定结果：未到时长、已唤醒、或已取消。 */
export type HoldOutcome = 'pending' | 'triggered' | 'cancelled';

/**
 * 长按到点后的结论。
 *
 * 只有 start 返回 true 的那一次按键才该走到这里；elapsedMs 是按住的时长。
 */
export function resolveSpaceHold(started: boolean, elapsedMs: number): HoldOutcome {
  if (!started) return 'cancelled';
  return elapsedMs >= SPACE_HOLD_MS ? 'triggered' : 'cancelled';
}

/** 唤醒进度填充比例，钳在 0 到 1；用于线性进度与倒计时反馈。 */
export function spaceHoldProgress(elapsedMs: number): number {
  if (!Number.isFinite(elapsedMs) || elapsedMs <= 0) return 0;
  return Math.min(1, elapsedMs / SPACE_HOLD_MS);
}

/** 蓄力倒计时文案（例如 2.4s），供坞内蓄力提示带展示。 */
export function formatHoldRemaining(progress: number): string {
  const clamped = Number.isFinite(progress) ? Math.min(1, Math.max(0, progress)) : 0;
  const remaining = Math.max(0.1, ((1 - clamped) * SPACE_HOLD_MS) / 1000);
  return `${remaining.toFixed(1)}s`;
}

/** 进度是否足以显示：太短的轻点不画进度，避免一闪而过的抖动。 */
export function shouldShowHoldProgress(elapsedMs: number): boolean {
  return elapsedMs > 0 && spaceHoldProgress(elapsedMs) < 1;
}
